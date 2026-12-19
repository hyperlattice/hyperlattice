use crate::app::{Action, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec, Registry};
use crate::keymap::Keymap;
use crate::layout::{Layout, MAX_COMPOSER_LINES};
use crate::model::Model;
use crate::picker::{Item, Kind, Purpose, SettingKind, Spec};
use crate::prefs::{Prefs, Preset, PromptStashEntry, StashedImage, Template};
use crate::prompt_history;
use crate::theme::Role;
use crate::{paths, ui};
use chrono::{DateTime, Duration, Utc};
use hl_core::{
    Attachment, EngineCommand, Notice, NoticeLevel, SessionId, SessionSetting, SessionStatus,
    TurnQueueChange, TurnQueueEntry, TurnQueueId, TurnQueueKind, apply_turn_queue_changes,
    fold_search_text,
};
use ratatui::buffer::{Buffer, Cell};
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Margin, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Borders, Widget};
use ratatui_textarea::{CursorMove, TextArea, WrapMode};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum VimMode {
    #[default]
    Insert,
    Normal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modal {
    ScopedModels { cursor: usize },
    StatusLine { cursor: usize },
    Presets { cursor: usize },
}

type QueuePayloadKey = (SessionId, TurnQueueId);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueueSelection {
    Shared(TurnQueueId),
    Local(usize),
}

fn migrate_queue_payload_keys(
    payloads: &mut HashMap<QueuePayloadKey, SharedPromptPayload>,
    old: SessionId,
    new: SessionId,
) {
    let keys = payloads
        .keys()
        .filter(|(owner, _)| *owner == old)
        .copied()
        .collect::<Vec<_>>();
    for (owner, id) in keys {
        if let Some(prompt) = payloads.remove(&(owner, id)) {
            payloads.insert((new, id), prompt);
        }
    }
}

fn migrate_owned_queue_keys(owned: &mut HashSet<QueuePayloadKey>, old: SessionId, new: SessionId) {
    let keys = owned
        .iter()
        .filter(|(owner, _)| *owner == old)
        .copied()
        .collect::<Vec<_>>();
    for (_, id) in keys {
        owned.remove(&(old, id));
        owned.insert((new, id));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SharedEdit {
    key: QueuePayloadKey,
    conflicted: bool,
}

impl SharedEdit {
    fn new(key: QueuePayloadKey) -> Self {
        Self {
            key,
            conflicted: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    input: TextArea<'static>,
    attachments: Vec<Attachment>,
    queues: HashMap<SessionId, VecDeque<Prompt>>,
    shared_queues: HashMap<SessionId, Vec<TurnQueueEntry>>,
    shared_payloads: HashMap<QueuePayloadKey, SharedPromptPayload>,
    pending_shared_payloads: HashMap<QueuePayloadKey, SharedPromptPayload>,
    owned_shared: HashSet<QueuePayloadKey>,
    editing_shared: Option<SharedEdit>,
    queue_action: Option<(SessionId, QueueSelection)>,
    host_drain_pending: HashSet<SessionId>,
    cancelled_shared: HashMap<SessionId, Vec<Prompt>>,
    drafts: HashMap<SessionId, Draft>,
    dismissed_suggestions: HashMap<SessionId, String>,
    session: Option<SessionId>,
    slash: Option<usize>,
    modal: Option<Modal>,
    mention_request: Option<(SessionId, usize, usize)>,
    history: Option<(usize, TextArea<'static>, bool)>,
    literal_prompt_entries: HashSet<String>,
    kill_ring: Vec<String>,
    last_yank: Option<(usize, usize)>,
    vim_enabled: bool,
    vim_mode: VimMode,
    vim_pending: Option<char>,
    last_esc: Option<DateTime<Utc>>,
    last_ctrl_c: Option<DateTime<Utc>>,
    scoped_models: Vec<String>,
    last_model: Option<String>,
    last_effort: Option<String>,
    last_fast: Option<bool>,
    status_line: Option<Vec<String>>,
    presets: Vec<Preset>,
    saved_prompts: VecDeque<String>,
    history_entry_sources: HashMap<String, bool>,
    save_prompts: bool,
    templates: Vec<Template>,
    prompt_stash: VecDeque<PromptStashEntry>,
    prompt_stash_blobs: HashMap<PathBuf, Arc<Vec<u8>>>,
    pending_stash_restore: bool,
    pending_template: Option<String>,
    suppress_input_shortcuts: bool,
    accepted_suggestion: Option<String>,
    input_revision: u64,
    render_input_cache: RefCell<Option<InputRenderCache>>,
}

#[derive(Clone, Debug)]
struct InputRenderCache {
    revision: u64,
    width: u16,
    height: u16,
    input: TextArea<'static>,
    frame: Option<RenderedInput>,
}

pub(crate) fn mirror_dismissed_suggestions(target: &mut State, source: &State) {
    if target.dismissed_suggestions != source.dismissed_suggestions {
        target
            .dismissed_suggestions
            .clone_from(&source.dismissed_suggestions);
    }
}

#[derive(Clone, Debug, PartialEq)]
struct RenderKey {
    style: Style,
    cursor: Style,
    cursor_line: Style,
    selection: Style,
}

#[derive(Clone, Debug)]
struct RenderedInput {
    key: RenderKey,
    before: Vec<Cell>,
    after: Vec<Cell>,
}

#[derive(Clone, Debug)]
struct Draft {
    input: TextArea<'static>,
    attachments: Vec<Attachment>,
    history: Option<(usize, TextArea<'static>, bool)>,
    suppress_input_shortcuts: bool,
    editing_shared: Option<SharedEdit>,
}

#[derive(Clone, Debug)]
struct Prompt {
    text: String,
    attachments: Vec<Attachment>,
    expand_shortcuts: bool,
}

#[derive(Clone, Debug)]
struct SharedPromptPayload {
    attachments: Vec<Attachment>,
    attachment_revision: u32,
    expand_shortcuts: bool,
}

impl SharedPromptPayload {
    fn new(prompt: &Prompt, attachment_revision: u32) -> Self {
        Self {
            attachments: prompt.attachments.clone(),
            attachment_revision,
            expand_shortcuts: prompt.expand_shortcuts,
        }
    }

    fn into_prompt(self, text: String) -> Prompt {
        Prompt {
            text,
            attachments: self.attachments,
            expand_shortcuts: self.expand_shortcuts,
        }
    }
}

enum QueuedAttachmentChange {
    Unchanged,
    Unsupported,
    Splice {
        start: usize,
        remove: usize,
        insert: Vec<Attachment>,
        full: Option<Vec<Attachment>>,
    },
}

fn attachment_splice(
    original: &[Attachment],
    current: &[Attachment],
) -> (usize, usize, Vec<Attachment>) {
    let start = original
        .iter()
        .zip(current)
        .take_while(|(original, current)| original == current)
        .count();
    let mut suffix = 0;
    while suffix < original.len() - start
        && suffix < current.len() - start
        && original[original.len() - suffix - 1] == current[current.len() - suffix - 1]
    {
        suffix += 1;
    }
    let remove = original.len() - start - suffix;
    let insert = current[start..current.len() - suffix].to_vec();
    (start, remove, insert)
}

fn queued_attachment_change(
    original: Option<&SharedPromptPayload>,
    existing_count: usize,
    attachments: &[Attachment],
) -> QueuedAttachmentChange {
    if let Some(original) = original {
        let original_attachments = original.attachments.as_slice();
        if attachments == original_attachments {
            return QueuedAttachmentChange::Unchanged;
        }
        if original_attachments.len() != existing_count {
            if attachments.len() > original_attachments.len()
                && attachments.get(..original_attachments.len()) == Some(original_attachments)
            {
                return QueuedAttachmentChange::Splice {
                    start: existing_count,
                    remove: 0,
                    insert: attachments[original_attachments.len()..].to_vec(),
                    full: None,
                };
            }
            return QueuedAttachmentChange::Unsupported;
        }
        let (start, remove, insert) = attachment_splice(original_attachments, attachments);
        return QueuedAttachmentChange::Splice {
            start,
            remove,
            insert,
            full: Some(attachments.to_vec()),
        };
    }
    if attachments.is_empty() {
        return QueuedAttachmentChange::Unchanged;
    }
    QueuedAttachmentChange::Splice {
        start: existing_count,
        remove: 0,
        insert: attachments.to_vec(),
        full: (existing_count == 0).then(|| attachments.to_vec()),
    }
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    LargePaste {
        path: PathBuf,
        bytes: usize,
    },
    InsertText(String),
    AppendQuote(String),
    SetText(String),
    ExternalEdited(String),
    SessionChanged,
    SessionRemoved(SessionId),
    SessionReplaced {
        old: SessionId,
        new: SessionId,
    },
    PromptSuggestion {
        session: SessionId,
        suggestion: Option<String>,
    },
    Files {
        session: SessionId,
        paths: Vec<String>,
    },
    StashRestoreReady {
        entry: PromptStashEntry,
        images: Vec<Attachment>,
        missing: usize,
    },
    ValidatedAttachments {
        session: SessionId,
        existing: Vec<PathBuf>,
        missing: Vec<PathBuf>,
    },
    TurnEnded(SessionId),
    TurnCancelled(SessionId),
    TurnQueueSnapshot {
        entries: Vec<(SessionId, Vec<TurnQueueEntry>)>,
    },
    TurnQueue {
        session: SessionId,
        entries: Vec<TurnQueueEntry>,
    },
    TurnQueueChanges {
        session: SessionId,
        changes: Vec<TurnQueueChange>,
    },
    TurnQueueCancelled {
        session: SessionId,
        entries: Vec<TurnQueueEntry>,
    },
    PromptHistoryLoaded(Vec<crate::prompt_history::Entry>),
    Attach(Attachment),
    Picked {
        tag: String,
        value: String,
    },
}

pub fn commands() -> Vec<CommandSpec> {
    [
        ("composer.clear", "Composer: clear the input"),
        ("composer.cancelEdit", "Composer: cancel queued-prompt edit"),
        ("composer.stash", "Composer: stash or restore the input"),
        ("composer.paste", "Composer: paste from the clipboard"),
        (
            "composer.pasteInline",
            "Composer: paste inline without a file attachment",
        ),
        (
            "composer.sendNext",
            "Composer: send and go to the next chat",
        ),
        ("composer.attach", "Composer: attach a file or folder"),
        ("composer.account", "Composer: switch active account"),
        ("composer.model", "Composer: choose a model"),
        (
            "composer.cycleModelForward",
            "Composer: cycle to next model",
        ),
        (
            "composer.cycleModelBackward",
            "Composer: cycle to previous model",
        ),
        (
            "composer.scopedModels",
            "Composer: configure scoped models for cycling",
        ),
        ("composer.effort", "Composer: choose a reasoning level"),
        ("composer.effortUp", "Composer: raise reasoning level"),
        ("composer.effortDown", "Composer: lower reasoning level"),
        (
            "composer.cycleEffort",
            "Composer: cycle reasoning / thinking level",
        ),
        ("composer.mode", "Composer: choose an interaction mode"),
        ("composer.cycleMode", "Composer: toggle build / plan mode"),
        ("composer.plan", "Composer: switch to plan mode"),
        ("composer.permission", "Composer: choose a permission mode"),
        ("composer.fast", "Composer: toggle fast mode"),
        ("composer.vim", "Composer: toggle Vim editing mode"),
        ("composer.statusline", "Composer: customize the command bar"),
        ("composer.presets", "Composer: manage and run saved presets"),
        (
            "composer.saveTemplate",
            "Composer: save the input as a prompt template",
        ),
        (
            "composer.template",
            "Composer: insert a saved prompt template",
        ),
        (
            "composer.deleteTemplate",
            "Composer: delete a saved prompt template",
        ),
        (
            "composer.searchHistory",
            "Composer: reverse search prompt history",
        ),
        (
            "composer.clearHistory",
            "Composer: clear saved prompt history",
        ),
        (
            "composer.togglePromptHistory",
            "Composer: toggle saving prompt history",
        ),
        (
            "composer.externalEditor",
            "Composer: edit prompt in external editor",
        ),
        (
            "composer.steer",
            "Composer: steer the running turn with current input",
        ),
        ("composer.queue", "Composer: queue a follow-up prompt"),
        (
            "composer.queueInspect",
            "Composer: inspect queued follow-ups",
        ),
        (
            "composer.steerQueued",
            "Composer: send the oldest queued follow-up now",
        ),
        (
            "composer.queueMove",
            "Composer: reorder queued follow-up prompts",
        ),
        (
            "composer.queueRemove",
            "Composer: remove a queued follow-up prompt",
        ),
        (
            "composer.queueEdit",
            "Composer: edit a queued follow-up prompt",
        ),
        (
            "composer.research",
            "Composer: research a topic with math and diagrams",
        ),
        (
            "composer.popQueued",
            "Composer: edit the last queued prompt",
        ),
        ("composer.slash", "Composer: open slash commands"),
        ("composer.mention", "Composer: mention a project file"),
    ]
    .into_iter()
    .map(|(id, title)| {
        let spec = CommandSpec::new(id, title);
        if matches!(
            id,
            "composer.attach" | "composer.queueMove" | "composer.queueRemove"
        ) {
            spec.requires_argument()
        } else {
            spec
        }
    })
    .collect()
}

pub fn apply_prefs(state: &mut State, prefs: &Prefs) {
    state.vim_enabled = prefs.vim_mode;
    state.vim_mode = VimMode::Insert;
    state.scoped_models = prefs.scoped_models.clone();
    state.last_model = prefs.last_model.clone();
    state.last_effort = prefs.last_effort.clone();
    state.last_fast = prefs.last_fast;
    state.status_line = prefs.status_line.clone();
    state.presets = prefs.presets.clone();
    state.save_prompts = prefs.save_prompt_history;
    if !state.save_prompts {
        state.saved_prompts.clear();
    }
    state.templates = prefs.templates.clone();
    state.prompt_stash = prefs.prompt_stash.iter().cloned().collect();
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.vim_mode = state.vim_enabled;
    prefs.scoped_models = state.scoped_models.clone();
    prefs.last_model = state.last_model.clone();
    prefs.last_effort = state.last_effort.clone();
    prefs.last_fast = state.last_fast;
    prefs.status_line = state.status_line.clone();
    prefs.presets = state.presets.clone();
    prefs.save_prompt_history = state.save_prompts;
    prefs.templates = state.templates.clone();
    prefs.prompt_stash = state.prompt_stash.iter().cloned().collect();
}

pub fn remember_setting(state: &mut State, setting: &SessionSetting) -> bool {
    match setting {
        SessionSetting::Model(model)
            if !model.trim().is_empty() && state.last_model.as_deref() != Some(model.as_str()) =>
        {
            state.last_model = Some(model.clone());
            true
        }
        SessionSetting::Effort(effort)
            if !effort.trim().is_empty()
                && state.last_effort.as_deref() != Some(effort.as_str()) =>
        {
            state.last_effort = Some(effort.clone());
            true
        }
        SessionSetting::Fast(fast) if state.last_fast != Some(*fast) => {
            state.last_fast = Some(*fast);
            true
        }
        _ => false,
    }
}

pub fn last_model(state: &State) -> Option<&str> {
    state.last_model.as_deref()
}

pub fn last_effort(state: &State) -> Option<&str> {
    state.last_effort.as_deref()
}

pub fn last_fast(state: &State) -> Option<bool> {
    state.last_fast
}

pub fn is_vim_insert(state: &State) -> bool {
    state.vim_enabled && state.vim_mode == VimMode::Insert
}

pub fn captures_input(state: &State) -> bool {
    state.slash.is_some() || state.modal.is_some()
}

pub(crate) fn is_editing_shared(state: &State) -> bool {
    state.editing_shared.is_some()
}

pub fn is_empty(state: &State) -> bool {
    state.input.is_empty() && state.attachments.is_empty()
}

pub(crate) fn draft_text(state: &State) -> Option<String> {
    let text = state.input.lines().join("\n");
    (!text.trim().is_empty()).then_some(text)
}

pub fn height(state: &State) -> u16 {
    let lines = state.input.lines().len() + usize::from(!state.attachments.is_empty());
    u16::try_from(lines).unwrap_or(u16::MAX)
}

pub(crate) fn wrapped_height(
    state: &State,
    width: u16,
    model: &Model,
    active: Option<SessionId>,
) -> u16 {
    let width = prompt_suggestion_width(width);
    if let Some(suggestion) =
        visible_prompt_suggestion(state, model, active, width, usize::from(MAX_COMPOSER_LINES))
    {
        return u16::try_from(wrap_prompt_suggestion(suggestion, width).len()).unwrap_or(u16::MAX);
    }
    let extra = state
        .input
        .lines()
        .iter()
        .map(|line| line.width().saturating_sub(1) / width)
        .sum::<usize>();
    height(state).saturating_add(u16::try_from(extra).unwrap_or(u16::MAX))
}

pub fn queued(state: &State, session: SessionId) -> usize {
    state.queues.get(&session).map_or(0, VecDeque::len)
        + state.shared_queues.get(&session).map_or(0, Vec::len)
}

pub(crate) const LARGE_PASTE_BYTES: usize = 32 * 1024;

fn format_size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    }
}

fn submit(session: SessionId, prompt: Prompt) -> Action {
    Action::SubmitPrompt {
        session,
        text: prompt.text,
        attachments: prompt.attachments,
    }
}

fn start_chat(state: &mut State, text: String) -> Vec<Action> {
    if text.trim().is_empty() && state.attachments.is_empty() {
        return Vec::new();
    }
    let attachments = std::mem::take(&mut state.attachments);
    reset_input(state);
    vec![Action::StartChat {
        text,
        attachments,
        select: true,
    }]
}

fn host_queue_prompt(prompt: &mut Prompt, cx: &UpdateCx, session: SessionId) -> bool {
    if prompt.expand_shortcuts
        && !prompt.attachments.is_empty()
        && let Some(expanded) = expand_project_prompt(prompt.text.trim(), cx, session)
    {
        prompt.text = expanded;
        prompt.expand_shortcuts = false;
    }
    if prompt.expand_shortcuts && prompt.attachments.is_empty() {
        let text = prompt.text.trim();
        if text.starts_with('!')
            || resolve_slash_command(text, cx, Some(session), Some(session)).is_some()
        {
            return false;
        }
    }
    true
}

fn enqueue_prompt(
    state: &mut State,
    cx: &UpdateCx,
    session: SessionId,
    prompt: Prompt,
) -> Vec<Action> {
    if cx.model.turn_running(session) {
        let mut prompt = prompt;
        let blocked_by_local_work = state
            .queues
            .get(&session)
            .is_some_and(|queue| !queue.is_empty());
        if !blocked_by_local_work && host_queue_prompt(&mut prompt, cx, session) {
            let id = TurnQueueId::random();
            state
                .pending_shared_payloads
                .insert((session, id), SharedPromptPayload::new(&prompt, 0));
            state.owned_shared.insert((session, id));
            state
                .shared_queues
                .entry(session)
                .or_default()
                .push(TurnQueueEntry {
                    id,
                    kind: TurnQueueKind::Prompt,
                    text: prompt.text.as_str().into(),
                    attachment_count: prompt.attachments.len(),
                    attachment_revision: 0,
                });
            return vec![Action::QueuePrompt {
                session,
                id,
                text: prompt.text,
                attachments: prompt.attachments,
            }];
        }
        state.queues.entry(session).or_default().push_back(prompt);
        Vec::new()
    } else {
        dispatch_prompt(state, session, prompt, cx)
    }
}

fn enqueue_with_shortcuts(
    state: &mut State,
    cx: &UpdateCx,
    text: String,
    expand_shortcuts: bool,
) -> Vec<Action> {
    let Some(session) = cx.active else {
        return start_chat(state, text);
    };
    if text.is_empty() && state.attachments.is_empty() {
        return Vec::new();
    }
    let prompt = Prompt {
        text,
        attachments: std::mem::take(&mut state.attachments),
        expand_shortcuts,
    };
    reset_input(state);
    enqueue_prompt(state, cx, session, prompt)
}

fn queue_overview(state: &State, session: Option<SessionId>) -> Vec<Action> {
    let Some(session) = session else {
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "Open a chat before inspecting queued follow-ups.".into(),
        })];
    };
    let shared = state
        .shared_queues
        .get(&session)
        .cloned()
        .unwrap_or_default();
    let local = state.queues.get(&session).cloned().unwrap_or_default();
    let total = shared.len() + local.len();
    if total == 0 {
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "No follow-ups are queued. Type a message after /queue to add one.".into(),
        })];
    }
    let item =
        |index: usize, text: &str, attachments: usize, origin: &str, kind: &str, value: String| {
            let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let summary: String = one_line.chars().take(72).collect();
            let attachments = if attachments == 0 {
                String::new()
            } else {
                format!(" · {attachments} attachment(s)")
            };
            Item::new(value, format!("{}. {summary}", index + 1)).detail(format!(
                "position {} of {} · {origin} · {kind}{attachments}",
                index + 1,
                total
            ))
        };
    let kind_label = |kind: &TurnQueueKind| match kind {
        TurnQueueKind::Prompt => "prompt",
        TurnQueueKind::Compact => "compact",
        TurnQueueKind::Review => "review",
    };
    let mut items: Vec<Item> = shared
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let key = (session, entry.id);
            let origin = if let Some(edit) = state.editing_shared.filter(|edit| edit.key == key) {
                let owner = if state.owned_shared.contains(&key)
                    || state.pending_shared_payloads.contains_key(&key)
                {
                    "you"
                } else {
                    "shared"
                };
                match (edit.conflicted, owner) {
                    (true, "you") => "editing conflict · you",
                    (true, _) => "editing conflict · shared",
                    (false, "you") => "editing · you",
                    (false, _) => "editing · shared",
                }
            } else if state.pending_shared_payloads.contains_key(&key) {
                "you · sending"
            } else if state.owned_shared.contains(&key) {
                "you"
            } else {
                "shared"
            };
            item(
                index,
                &entry.text,
                entry.attachment_count,
                origin,
                kind_label(&entry.kind),
                format!("{session}:s:{}", entry.id),
            )
        })
        .collect();
    items.extend(local.iter().enumerate().map(|(index, prompt)| {
        let kind = if prompt.text.trim_start().starts_with('!') {
            "shell"
        } else {
            "client command"
        };
        item(
            shared.len() + index,
            &prompt.text,
            prompt.attachments.len(),
            "this client",
            kind,
            format!("{session}:l:{index}"),
        )
    }));
    vec![Action::OpenPicker(Spec {
        title: "Queued follow-ups (Enter for actions)".into(),
        kind: Kind::Search {
            items: items.into_iter().collect(),
            initial: String::new(),
        },
        purpose: Purpose::Module {
            owner: "composer",
            tag: "queue".into(),
        },
    })]
}

fn parse_queue_selection(value: &str) -> Option<(SessionId, QueueSelection)> {
    let mut parts = value.splitn(3, ':');
    let session = parts.next()?.parse().ok()?;
    let kind = parts.next()?;
    let value = parts.next()?;
    let selection = match kind {
        "s" => QueueSelection::Shared(value.parse().ok()?),
        "l" => QueueSelection::Local(value.parse().ok()?),
        _ => return None,
    };
    Some((session, selection))
}

fn queue_lengths(state: &State, session: SessionId) -> (usize, usize) {
    (
        state.shared_queues.get(&session).map_or(0, Vec::len),
        state.queues.get(&session).map_or(0, VecDeque::len),
    )
}

fn queue_position(state: &State, session: SessionId, selection: QueueSelection) -> Option<usize> {
    let (shared_len, _) = queue_lengths(state, session);
    match selection {
        QueueSelection::Shared(id) => state
            .shared_queues
            .get(&session)?
            .iter()
            .position(|entry| entry.id == id)
            .map(|index| index + 1),
        QueueSelection::Local(index) => state
            .queues
            .get(&session)
            .filter(|queue| index < queue.len())
            .map(|_| shared_len + index + 1),
    }
}

fn queue_selection_text(
    state: &State,
    session: SessionId,
    selection: QueueSelection,
) -> Option<String> {
    match selection {
        QueueSelection::Shared(id) => state
            .shared_queues
            .get(&session)?
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.text.to_string()),
        QueueSelection::Local(index) => state
            .queues
            .get(&session)?
            .get(index)
            .map(|prompt| prompt.text.clone()),
    }
}

fn queue_selection_editable(state: &State, session: SessionId, selection: QueueSelection) -> bool {
    match selection {
        QueueSelection::Shared(id) => state
            .shared_queues
            .get(&session)
            .and_then(|entries| entries.iter().find(|entry| entry.id == id))
            .is_some_and(|entry| entry.kind == TurnQueueKind::Prompt),
        QueueSelection::Local(_) => true,
    }
}

fn queue_unavailable() -> Vec<Action> {
    vec![Action::Notify(Notice {
        level: NoticeLevel::Info,
        text: "That queued follow-up is no longer available.".into(),
    })]
}

fn open_queue_actions(
    state: &mut State,
    session: SessionId,
    selection: QueueSelection,
) -> Vec<Action> {
    let Some(position) = queue_position(state, session, selection) else {
        return queue_unavailable();
    };
    let (shared_len, local_len) = queue_lengths(state, session);
    let total = shared_len + local_len;
    let mut items = Vec::new();
    if queue_selection_editable(state, session, selection) {
        let detail = match selection {
            QueueSelection::Shared(_) => "edit it in place from the composer",
            QueueSelection::Local(_) => "remove it from the queue and restore its text",
        };
        items.push(Item::new("edit", "Edit in composer").detail(detail));
    }
    if position == 1 {
        items.push(
            Item::new("steer", "Send / steer now")
                .detail("interrupt the running turn when the provider supports it"),
        );
    }
    if position > 1 {
        items.push(Item::new("up", "Move up"));
        items.push(Item::new("front", "Move to front"));
    }
    if position < total {
        items.push(Item::new("down", "Move down"));
        items.push(Item::new("end", "Move to end"));
    }
    items.push(Item::new("remove", "Remove").detail("delete it from the queue"));
    items.push(Item::new("copy", "Copy text"));
    state.queue_action = Some((session, selection));
    vec![Action::OpenPicker(Spec {
        title: format!("Queued follow-up {position} of {total}"),
        kind: Kind::List(items),
        purpose: Purpose::Module {
            owner: "composer",
            tag: "queue_action".into(),
        },
    })]
}

fn run_queue_action(
    state: &mut State,
    session: SessionId,
    selection: QueueSelection,
    action: &str,
) -> Vec<Action> {
    let Some(position) = queue_position(state, session, selection) else {
        return queue_unavailable();
    };
    let position_arg = || Some(position.to_string());
    match action {
        "edit" => edit_queued(state, Some(session), position_arg()),
        "remove" => remove_queued(state, Some(session), position_arg()),
        "up" => move_queued(state, Some(session), Some(format!("{position} up"))),
        "down" => move_queued(state, Some(session), Some(format!("{position} down"))),
        "front" => move_queued(state, Some(session), Some(format!("{position} 1"))),
        "end" => {
            let (shared_len, local_len) = queue_lengths(state, session);
            move_queued(
                state,
                Some(session),
                Some(format!("{position} {}", shared_len + local_len)),
            )
        }
        "copy" => {
            queue_selection_text(state, session, selection).map_or_else(queue_unavailable, |text| {
                vec![
                    Action::Effect(Effect::CopyText(text)),
                    Action::Notify(Notice {
                        level: NoticeLevel::Success,
                        text: "Copied queued follow-up.".into(),
                    }),
                ]
            })
        }
        "steer" => vec![Action::Command(
            Command::new("composer.steerQueued").for_session(session),
        )],
        _ => Vec::new(),
    }
}

fn move_queued(state: &mut State, session: Option<SessionId>, arg: Option<String>) -> Vec<Action> {
    let notice = |text: String| {
        vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text,
        })]
    };
    let Some(session) = session else {
        return notice("Open a chat before reordering queued follow-ups.".into());
    };
    let usage = "Use /queue-move <position> <up|down|new-position>.";
    let Some(arg) = arg.filter(|arg| !arg.trim().is_empty()) else {
        return notice(usage.into());
    };
    let parts = arg.split_whitespace().collect::<Vec<_>>();
    let [from, direction] = parts.as_slice() else {
        return notice(usage.into());
    };
    let Ok(from) = from.parse::<usize>() else {
        return notice(usage.into());
    };
    let shared_len = state.shared_queues.get(&session).map_or(0, Vec::len);
    let local_len = state.queues.get(&session).map_or(0, VecDeque::len);
    let total = shared_len + local_len;
    if total == 0 {
        return notice("No follow-ups are queued.".into());
    }
    if from == 0 || from > total {
        return notice(format!(
            "Queued position {from} is outside 1 through {total}."
        ));
    }
    let to = if direction.eq_ignore_ascii_case("up") {
        from.saturating_sub(1)
    } else if direction.eq_ignore_ascii_case("down") {
        if from == total { from } else { from + 1 }
    } else {
        match direction.parse::<usize>() {
            Ok(to) => to,
            Err(_) => return notice(usage.into()),
        }
    };
    if to == 0 || to > total {
        return notice(format!("New position {to} is outside 1 through {total}."));
    }
    if to == from {
        return notice(format!(
            "Queued follow-up {from} is already in that position."
        ));
    }
    if from <= shared_len || to <= shared_len {
        if from > shared_len || to > shared_len {
            return notice(
                "Shared and client-local queued items cannot be reordered across each other."
                    .into(),
            );
        }
        let Some(id) = state
            .shared_queues
            .get(&session)
            .and_then(|entries| entries.get(from - 1))
            .map(|entry| entry.id)
        else {
            return notice("That shared queued follow-up is no longer available.".into());
        };
        if let Some(entries) = state.shared_queues.get_mut(&session) {
            let entry = entries.remove(from - 1);
            entries.insert(to - 1, entry);
        }
        return vec![
            Action::Effect(Effect::Engine(EngineCommand::MoveQueuedPrompt {
                session,
                id,
                position: to - 1,
            })),
            Action::Notify(Notice {
                level: NoticeLevel::Info,
                text: format!("Moved queued follow-up from {from} to {to}."),
            }),
        ];
    }
    let local_from = from - shared_len;
    let local_to = to - shared_len;
    let Some(queue) = state.queues.get_mut(&session) else {
        return notice("No follow-ups are queued.".into());
    };
    let prompt = queue
        .remove(local_from - 1)
        .expect("validated local queue position");
    queue.insert(local_to - 1, prompt);
    notice(format!("Moved queued follow-up from {from} to {to}."))
}

fn remove_queued(
    state: &mut State,
    session: Option<SessionId>,
    arg: Option<String>,
) -> Vec<Action> {
    let notice = |text: String| {
        vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text,
        })]
    };
    let Some(session) = session else {
        return notice("Open a chat before removing queued follow-ups.".into());
    };
    let usage = "Use /queue-remove <position>.";
    let Some(arg) = arg.filter(|arg| !arg.trim().is_empty()) else {
        return notice(usage.into());
    };
    let Ok(position) = arg.trim().parse::<usize>() else {
        return notice(usage.into());
    };
    let shared_len = state.shared_queues.get(&session).map_or(0, Vec::len);
    let local_len = state.queues.get(&session).map_or(0, VecDeque::len);
    let total = shared_len + local_len;
    if total == 0 {
        return notice("No follow-ups are queued.".into());
    }
    if position == 0 || position > total {
        return notice(format!(
            "Queued position {position} is outside 1 through {total}."
        ));
    }
    if position <= shared_len {
        let Some(id) = state
            .shared_queues
            .get(&session)
            .and_then(|entries| entries.get(position - 1))
            .map(|entry| entry.id)
        else {
            return notice("That shared queued follow-up is no longer available.".into());
        };
        if let Some(entries) = state.shared_queues.get_mut(&session) {
            entries.remove(position - 1);
            if entries.is_empty() {
                state.shared_queues.remove(&session);
            }
        }
        return vec![
            Action::Effect(Effect::Engine(EngineCommand::RemoveQueuedPrompt {
                session,
                id,
            })),
            Action::Notify(Notice {
                level: NoticeLevel::Info,
                text: format!("Removed queued follow-up {position}."),
            }),
        ];
    }
    let local_position = position - shared_len;
    let Some(queue) = state.queues.get_mut(&session) else {
        return notice("No follow-ups are queued.".into());
    };
    queue
        .remove(local_position - 1)
        .expect("validated local queue position");
    if queue.is_empty() {
        state.queues.remove(&session);
    }
    notice(format!("Removed queued follow-up {position}."))
}

fn restore_prompt_in_editor(state: &mut State, prompt: Prompt) {
    reset_input(state);
    state.input.insert_str(&prompt.text);
    state.attachments = prompt.attachments;
    state.suppress_input_shortcuts = !prompt.expand_shortcuts;
}

fn restore_shared_prompt(
    state: &mut State,
    session: SessionId,
    entry: TurnQueueEntry,
) -> Vec<Action> {
    if entry.kind != TurnQueueKind::Prompt {
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "Only queued prompts can be restored to the editor.".into(),
        })];
    }
    let payload = state
        .shared_payloads
        .remove(&(session, entry.id))
        .or_else(|| state.pending_shared_payloads.remove(&(session, entry.id)));
    let prompt = payload
        .map(|payload| payload.into_prompt(entry.text.to_string()))
        .unwrap_or_else(|| Prompt {
            text: entry.text.to_string(),
            attachments: Vec::new(),
            expand_shortcuts: true,
        });
    if let Some(entries) = state.shared_queues.get_mut(&session)
        && let Some(index) = entries.iter().rposition(|queued| queued.id == entry.id)
    {
        entries.remove(index);
        if entries.is_empty() {
            state.shared_queues.remove(&session);
        }
    }
    state.shared_payloads.remove(&(session, entry.id));
    state.pending_shared_payloads.remove(&(session, entry.id));
    state.owned_shared.remove(&(session, entry.id));
    restore_prompt_in_editor(state, prompt);
    vec![
        Action::Effect(Effect::Engine(EngineCommand::RemoveQueuedPrompt {
            session,
            id: entry.id,
        })),
        Action::Focus(Focus::Composer),
    ]
}

fn shared_edit_conflicts_with_entries(
    state: &State,
    session: SessionId,
    entries: &[TurnQueueEntry],
) -> bool {
    let Some(edit) = state.editing_shared else {
        return false;
    };
    if edit.key.0 != session {
        return false;
    }
    let Some(incoming) = entries.iter().find(|entry| entry.id == edit.key.1) else {
        return false;
    };
    state
        .shared_queues
        .get(&session)
        .and_then(|entries| entries.iter().find(|current| current.id == edit.key.1))
        .is_some_and(|current| current != incoming)
}

fn shared_edit_conflict_action() -> Action {
    Action::Notify(Notice {
        level: NoticeLevel::Warning,
        text: "This queued prompt was edited elsewhere; the picker shows it, and submitting now will overwrite it."
            .into(),
    })
}

fn discard_stale_shared_payload(state: &mut State, key: QueuePayloadKey, revision: u32) {
    if state
        .shared_payloads
        .get(&key)
        .is_some_and(|payload| payload.attachment_revision != revision)
    {
        state.shared_payloads.remove(&key);
    }
    if state
        .pending_shared_payloads
        .get(&key)
        .is_some_and(|payload| payload.attachment_revision != revision)
    {
        state.pending_shared_payloads.remove(&key);
    }
}

fn discard_stale_shared_payloads(state: &mut State) {
    let revisions: HashMap<QueuePayloadKey, u32> = state
        .shared_queues
        .iter()
        .flat_map(|(session, entries)| {
            entries
                .iter()
                .map(|entry| ((*session, entry.id), entry.attachment_revision))
        })
        .collect();
    let fresh = |key: &QueuePayloadKey, payload: &SharedPromptPayload| {
        revisions
            .get(key)
            .is_none_or(|revision| *revision == payload.attachment_revision)
    };
    state
        .shared_payloads
        .retain(|key, payload| fresh(key, payload));
    state
        .pending_shared_payloads
        .retain(|key, payload| fresh(key, payload));
}

fn edit_shared_prompt_in_place(
    state: &mut State,
    session: SessionId,
    entry: TurnQueueEntry,
) -> Vec<Action> {
    if entry.kind != TurnQueueKind::Prompt {
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "Only queued prompts can be edited in place.".into(),
        })];
    }
    let key = (session, entry.id);
    discard_stale_shared_payload(state, key, entry.attachment_revision);
    let payload = state
        .shared_payloads
        .get(&key)
        .or_else(|| state.pending_shared_payloads.get(&key))
        .cloned();
    let preserves_hidden_attachments = payload.is_none() && entry.attachment_count > 0;
    let prompt = payload
        .map(|payload| payload.into_prompt(entry.text.to_string()))
        .unwrap_or_else(|| Prompt {
            text: entry.text.to_string(),
            attachments: Vec::new(),
            expand_shortcuts: true,
        });
    restore_prompt_in_editor(state, prompt);
    state.editing_shared = Some(SharedEdit::new(key));
    let text = if preserves_hidden_attachments {
        "Editing the queued prompt in place; hidden attachments are preserved and new ones are appended."
    } else {
        "Editing the queued prompt in place; Ctrl+C cancels the edit."
    };
    vec![
        Action::Focus(Focus::Composer),
        Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: text.into(),
        }),
    ]
}

fn edit_queued(state: &mut State, session: Option<SessionId>, arg: Option<String>) -> Vec<Action> {
    let notice = |text: String| {
        vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text,
        })]
    };
    let Some(session) = session else {
        return notice("Open a chat before editing queued follow-ups.".into());
    };
    let usage = "Use /queue-edit [position].";
    let shared_len = state.shared_queues.get(&session).map_or(0, Vec::len);
    let local_len = state.queues.get(&session).map_or(0, VecDeque::len);
    let total = shared_len + local_len;
    if total == 0 {
        return notice("No follow-ups are queued.".into());
    }
    let position = match arg.filter(|arg| !arg.trim().is_empty()) {
        Some(arg) => match arg.trim().parse::<usize>() {
            Ok(position) => position,
            Err(_) => return notice(usage.into()),
        },
        None => total,
    };
    if position == 0 || position > total {
        return notice(format!(
            "Queued position {position} is outside 1 through {total}."
        ));
    }
    if position <= shared_len {
        let Some(entry) = state
            .shared_queues
            .get(&session)
            .and_then(|entries| entries.get(position - 1))
            .cloned()
        else {
            return notice("That shared queued follow-up is no longer available.".into());
        };
        return edit_shared_prompt_in_place(state, session, entry);
    }
    let local_position = position - shared_len;
    let Some(queue) = state.queues.get_mut(&session) else {
        return notice("No follow-ups are queued.".into());
    };
    let prompt = queue
        .remove(local_position - 1)
        .expect("validated local queue position");
    if queue.is_empty() {
        state.queues.remove(&session);
    }
    restore_prompt_in_editor(state, prompt);
    vec![Action::Focus(Focus::Composer)]
}

fn send_with_shortcuts(
    state: &mut State,
    cx: &UpdateCx,
    text: String,
    expand_shortcuts: bool,
) -> Vec<Action> {
    let Some(session) = cx.active else {
        return start_chat(state, text);
    };
    if text.is_empty() && state.attachments.is_empty() {
        return Vec::new();
    }
    dismiss_prompt_suggestion(state, cx);
    if cx.model.turn_running(session) {
        let can_steer = cx
            .model
            .session(session)
            .and_then(|meta| cx.model.capabilities.get(&meta.account))
            .is_some_and(|caps| caps.steer);
        if can_steer {
            return steer(state, cx, text);
        }
        return enqueue_with_shortcuts(state, cx, text, expand_shortcuts);
    }
    let prompt = Prompt {
        text,
        attachments: std::mem::take(&mut state.attachments),
        expand_shortcuts,
    };
    reset_input(state);
    vec![submit(session, prompt)]
}

fn is_shell_input(state: &State) -> bool {
    !state.suppress_input_shortcuts
        && state
            .input
            .lines()
            .first()
            .is_some_and(|line| line.starts_with('!'))
}

fn is_local_shell_input(state: &State) -> bool {
    !state.suppress_input_shortcuts
        && state
            .input
            .lines()
            .first()
            .is_some_and(|line| line.starts_with("!!"))
}

fn push_kill(state: &mut State, text: String) {
    if text.is_empty() {
        return;
    }
    state.kill_ring.push(text);
    if state.kill_ring.len() > 24 {
        state.kill_ring.remove(0);
    }
    state.last_yank = None;
}

fn yank(state: &mut State) {
    let Some(text) = state.kill_ring.last().cloned() else {
        return;
    };
    let len = text.chars().count();
    state.input.insert_str(&text);
    state.last_yank = Some((state.kill_ring.len() - 1, len));
}

fn yank_pop(state: &mut State) {
    let Some((index, prev_len)) = state.last_yank else {
        return;
    };
    if state.kill_ring.len() <= 1 {
        return;
    }
    for _ in 0..prev_len {
        state.input.delete_char();
    }
    let next = if index == 0 {
        state.kill_ring.len() - 1
    } else {
        index - 1
    };
    let text = state.kill_ring[next].clone();
    let len = text.chars().count();
    state.input.insert_str(&text);
    state.last_yank = Some((next, len));
}

fn steer(state: &mut State, cx: &UpdateCx, text: String) -> Vec<Action> {
    let Some(session) = cx.active else {
        return Vec::new();
    };
    if text.is_empty() && state.attachments.is_empty() {
        return Vec::new();
    }
    let attachments = std::mem::take(&mut state.attachments);
    reset_input(state);
    if cx.model.turn_running(session) {
        vec![Action::SteerTurn {
            session,
            text,
            attachments,
        }]
    } else {
        vec![Action::SubmitPrompt {
            session,
            text,
            attachments,
        }]
    }
}

const PROMPT_STASH_LIMIT: usize = 100;
const PROMPT_STASH_IMAGE_BYTES_LIMIT: u64 = 80 * 1024 * 1024;

pub(crate) fn hex_digest(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn image_blob_file(mime: &str, data: &[u8]) -> PathBuf {
    let extension = match mime.split(';').next().unwrap_or_default() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "bin",
    };
    PathBuf::from("prompt-stash-images").join(format!("{}.{extension}", hex_digest(data)))
}

type PromptStashBlob = (PathBuf, Arc<Vec<u8>>);

fn stash_entry(
    text: String,
    attachments: Vec<Attachment>,
    original: Option<String>,
) -> (PromptStashEntry, Vec<PromptStashBlob>, u64) {
    let mut entry = PromptStashEntry {
        text,
        original,
        ..PromptStashEntry::default()
    };
    let mut blobs = Vec::new();
    let mut image_bytes = 0;
    for attachment in attachments {
        match attachment {
            Attachment::File(path) => entry.files.push(path),
            Attachment::Image { mime, data } => {
                let file = image_blob_file(&mime, &data);
                image_bytes += data.len() as u64;
                entry.images.push(StashedImage {
                    mime,
                    file: file.clone(),
                    size_bytes: data.len() as u64,
                });
                blobs.push((file, data));
            }
        }
    }
    (entry, blobs, image_bytes)
}

fn stash_file_attachments(entry: &PromptStashEntry) -> Vec<Attachment> {
    entry.files.iter().cloned().map(Attachment::File).collect()
}

fn finish_restore_stash(
    state: &mut State,
    entry: PromptStashEntry,
    images: Vec<Attachment>,
    missing: usize,
) -> Vec<Action> {
    state.pending_stash_restore = false;
    reset_input(state);
    state.input.insert_str(&entry.text);
    if let Some(original) = entry.original.as_deref() {
        let mut draft = TextArea::default();
        draft.insert_str(original);
        state.history = Some((0, draft, false));
    }
    state.attachments = stash_file_attachments(&entry);
    state.attachments.extend(images);
    let text = if missing == 0 {
        "Restored the stashed prompt.".to_owned()
    } else {
        format!("Restored the stashed prompt; {missing} image(s) could not be read.")
    };
    vec![
        Action::Effect(Effect::SavePrefs),
        Action::Effect(Effect::PrunePromptStashImages),
        Action::Focus(Focus::Composer),
        Action::Notify(Notice {
            level: if missing == 0 {
                NoticeLevel::Success
            } else {
                NoticeLevel::Warning
            },
            text,
        }),
    ]
}

fn stash_preview(entry: &PromptStashEntry) -> String {
    let first = entry
        .text
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(str::trim)
        .unwrap_or("(attachments)");
    let preview: String = first.chars().take(80).collect();
    if first.chars().count() > 80 {
        format!("{preview}…")
    } else {
        preview
    }
}

pub(crate) fn prompt_stash_blobs(state: &State) -> &HashMap<PathBuf, Arc<Vec<u8>>> {
    &state.prompt_stash_blobs
}

pub(crate) fn clear_prompt_stash_blobs(state: &mut State, persisted: &[PathBuf]) {
    for path in persisted {
        state.prompt_stash_blobs.remove(path);
    }
}

fn restore_stash(state: &mut State, index: usize) -> Vec<Action> {
    let Some(entry) = state.prompt_stash.remove(index) else {
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "That stashed prompt is no longer available.".into(),
        })];
    };
    if entry.images.is_empty() {
        return finish_restore_stash(state, entry, Vec::new(), 0);
    }
    state.pending_stash_restore = true;
    vec![
        Action::Effect(Effect::SavePrefs),
        Action::Effect(Effect::ReadPromptStashImages(entry)),
    ]
}

fn stash_or_restore(state: &mut State) -> Vec<Action> {
    if state.pending_stash_restore {
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "Restoring stashed images…".into(),
        })];
    }
    if !is_empty(state) {
        let text = state.input.lines().join("\n");
        if text.trim().is_empty() && state.attachments.is_empty() {
            reset_input(state);
        } else {
            if state.prompt_stash.len() >= PROMPT_STASH_LIMIT {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Warning,
                    text: format!(
                        "Prompt stash is full ({PROMPT_STASH_LIMIT}); restore one before stashing another."
                    ),
                })];
            }
            let prospective_image_bytes: u64 = state
                .attachments
                .iter()
                .map(|attachment| match attachment {
                    Attachment::Image { data, .. } => data.len() as u64,
                    Attachment::File(_) => 0,
                })
                .fold(0, u64::saturating_add);
            let existing_image_bytes: u64 = state
                .prompt_stash
                .iter()
                .flat_map(|entry| entry.images.iter())
                .map(|image| image.size_bytes)
                .fold(0, u64::saturating_add);
            if prospective_image_bytes > 0
                && existing_image_bytes.saturating_add(prospective_image_bytes)
                    > PROMPT_STASH_IMAGE_BYTES_LIMIT
            {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Warning,
                    text: "Prompt stash image storage is full; restore or send an image draft before stashing another.".into(),
                })];
            }
            let attachments = std::mem::take(&mut state.attachments);
            let original = state
                .history
                .as_ref()
                .map(|(_, draft, _)| draft.lines().join("\n"));
            let (entry, blobs, _) = stash_entry(text, attachments, original);
            for (file, data) in blobs {
                state.prompt_stash_blobs.insert(file, data);
            }
            state.prompt_stash.push_front(entry);
            reset_input(state);
            return vec![
                Action::Effect(Effect::SavePrefs),
                Action::Notify(Notice {
                    level: NoticeLevel::Success,
                    text: format!("Stashed the prompt ({} saved).", state.prompt_stash.len()),
                }),
            ];
        }
    }
    match state.prompt_stash.len() {
        0 => vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "No stashed prompts.".into(),
        })],
        1 => restore_stash(state, 0),
        _ => {
            let items: Vec<Item> = state
                .prompt_stash
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    let attachments = entry.files.len() + entry.images.len();
                    let detail = if attachments == 0 {
                        format!("{} line(s)", entry.text.lines().count())
                    } else {
                        format!("{attachments} attachment(s)")
                    };
                    Item::new(index.to_string(), stash_preview(entry))
                        .detail(detail)
                        .search(&entry.text)
                })
                .collect();
            vec![Action::OpenPicker(Spec {
                title: "Restore a stashed prompt".into(),
                kind: Kind::Search {
                    items: items.into_iter().collect(),
                    initial: String::new(),
                },
                purpose: Purpose::Module {
                    owner: "composer",
                    tag: "prompt_stash".into(),
                },
            })]
        }
    }
}

fn accept_prompt_suggestion(state: &mut State, cx: &UpdateCx) -> bool {
    if !is_empty(state) || !state.attachments.is_empty() {
        return false;
    }
    let Some(suggestion) = visible_prompt_suggestion(
        state,
        cx.model,
        cx.active,
        prompt_suggestion_width(cx.layout.composer.width),
        usize::from(cx.layout.input.height),
    )
    .map(str::to_owned) else {
        return false;
    };
    reset_input(state);
    state.input.insert_str(&suggestion);
    state.input.move_cursor(CursorMove::End);
    state.suppress_input_shortcuts = true;
    state.accepted_suggestion = Some(suggestion);
    true
}

fn dismiss_prompt_suggestion(state: &mut State, cx: &UpdateCx) -> bool {
    let Some(session) = cx.active else {
        return false;
    };
    let Some(suggestion) = visible_prompt_suggestion(
        state,
        cx.model,
        cx.active,
        prompt_suggestion_width(cx.layout.composer.width),
        usize::from(cx.layout.input.height),
    )
    .map(str::to_owned) else {
        return false;
    };
    state.dismissed_suggestions.insert(session, suggestion);
    true
}

fn reset_input(state: &mut State) {
    state.input = TextArea::default();
    state.slash = None;
    state.mention_request = None;
    state.history = None;
    state.vim_pending = None;
    state.last_yank = None;
    state.suppress_input_shortcuts = false;
    state.accepted_suggestion = None;
}

fn advance_after_submit(
    state: &State,
    cx: &UpdateCx,
    queued_before: usize,
    mut actions: Vec<Action>,
) -> Vec<Action> {
    let queued_prompt = cx
        .active
        .is_some_and(|session| queued(state, session) > queued_before);
    let submitted = actions.iter().any(|action| {
        matches!(
            action,
            Action::StartChat { .. }
                | Action::SubmitPrompt { .. }
                | Action::QueuePrompt { .. }
                | Action::SteerTurn { .. }
        )
    });
    if submitted || queued_prompt {
        for action in &mut actions {
            if let Action::StartChat { select, .. } = action {
                *select = false;
            }
        }
        actions.push(Action::Command(Command::new("session.nextSidebar")));
    }
    actions
}

fn drain_local_queue(state: &mut State, cx: &UpdateCx, session: SessionId) -> Vec<Action> {
    let mut actions = Vec::new();
    while let Some(queue) = state.queues.get_mut(&session) {
        let Some(prompt) = queue.pop_front() else {
            break;
        };
        if queue.is_empty() {
            state.queues.remove(&session);
        }
        let dispatched = dispatch_prompt(state, session, prompt, cx);
        let starts = starts_turn(state, cx, &dispatched);
        actions.extend(dispatched);
        if starts || !state.queues.contains_key(&session) {
            break;
        }
    }
    actions
}

fn queued_active(state: &State, cx: &UpdateCx) -> usize {
    cx.active.map_or(0, |session| queued(state, session))
}

fn submit_current_input_and_next(state: &mut State, cx: &UpdateCx) -> Vec<Action> {
    if is_empty(state) {
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "Type a prompt before sending and moving to the next chat.".into(),
        })];
    }
    let queued_before = queued_active(state, cx);
    let actions = submit_current_input(state, cx);
    advance_after_submit(state, cx, queued_before, actions)
}

fn submit_arg_and_next(state: &mut State, cx: &UpdateCx, text: String) -> Vec<Action> {
    let queued_before = queued_active(state, cx);
    let actions = send_with_shortcuts(state, cx, text, !state.suppress_input_shortcuts);
    advance_after_submit(state, cx, queued_before, actions)
}

fn prompt_is_literal(state: &State, cx: &UpdateCx, text: &str, transcript_source: bool) -> bool {
    let trimmed = text.trim();
    if state.literal_prompt_entries.contains(trimmed) {
        return true;
    }
    if !(trimmed.starts_with('/') || trimmed.starts_with('!')) {
        return false;
    }
    if transcript_source
        && !state
            .saved_prompts
            .iter()
            .any(|saved| saved.trim() == trimmed)
    {
        return true;
    }
    let slash_command = trimmed
        .starts_with('/')
        .then(|| resolve_slash_command(trimmed, cx, cx.active, None))
        .flatten();
    if slash_command
        .as_ref()
        .is_some_and(|command| command.id == "composer.slash")
    {
        return false;
    }
    slash_command.is_some()
        && !trimmed.contains(char::is_whitespace)
        && cx
            .model
            .transcripts
            .values()
            .flat_map(|transcript| transcript.user_messages())
            .any(|prompt| prompt.trim() == trimmed)
}
fn history(state: &mut State, cx: &UpdateCx, older: bool) {
    let next = match (&state.history, older) {
        (None, true) => 0,
        (Some((index, _, _)), true) => index + 1,
        (Some((index, _, _)), false) if *index > 0 => index - 1,
        (_, false) => {
            if let Some((_, draft, suppress)) = state.history.take() {
                state.input = draft;
                state.suppress_input_shortcuts = suppress;
            }
            return;
        }
    };
    let mut seen = HashSet::new();
    let recalled = cx
        .active_transcript()
        .into_iter()
        .flat_map(|transcript| transcript.user_messages().map(|text| (true, text)))
        .chain(
            state
                .saved_prompts
                .iter()
                .rev()
                .map(|text| (false, text.as_str())),
        )
        .filter(|(_, text)| seen.insert(*text))
        .nth(next)
        .map(|(transcript_source, text)| (transcript_source, text.to_owned()));
    if let Some((transcript_source, text)) = recalled {
        let mut recalled = TextArea::default();
        recalled.insert_str(&text);
        let previous_suppress = state.suppress_input_shortcuts;
        state.suppress_input_shortcuts = prompt_is_literal(state, cx, &text, transcript_source);
        let previous = std::mem::replace(&mut state.input, recalled);
        if let Some((index, _, _)) = &mut state.history {
            *index = next;
        } else {
            state.history = Some((next, previous, previous_suppress));
        }
    }
}

fn executable_slash_command(state: &State, cx: &UpdateCx, text: &str) -> Option<Command> {
    if state.suppress_input_shortcuts {
        return None;
    }
    let slash_name = text
        .strip_prefix('/')
        .and_then(|rest| {
            rest.split_once(char::is_whitespace)
                .map_or(Some(rest), |(name, _)| Some(name))
        })
        .unwrap_or("");
    let project_slash = cx
        .active
        .and_then(|session| cx.model.prompt_commands.get(&session))
        .into_iter()
        .flatten()
        .any(|entry| entry.name.eq_ignore_ascii_case(slash_name));
    if !(state.attachments.is_empty()
        || slash_name == "attach"
        || (project_slash && !builtin_slash_name(slash_name)))
    {
        return None;
    }
    let mut command = resolve_slash_command(text, cx, cx.active, None)?;
    if matches!(
        command.id.as_str(),
        "sidebar.projectIcon"
            | "sidebar.projectColor"
            | "sidebar.moveSessionUp"
            | "sidebar.moveSessionDown"
    ) {
        command.target = cx.active;
    }
    Some(command)
}

fn record_prompt(state: &mut State, cx: &UpdateCx, input: &str) -> Option<Action> {
    let text = input.trim();
    let shortcut = !state.suppress_input_shortcuts
        && ((state.attachments.is_empty() && text.starts_with('!'))
            || executable_slash_command(state, cx, text).is_some());
    let literal = state.suppress_input_shortcuts
        || ((text.starts_with('!') || text.starts_with('/')) && !shortcut);
    if !text.contains(char::is_whitespace) && executable_slash_command(state, cx, text).is_some() {
        return None;
    }
    if !text.is_empty() {
        if literal {
            state.literal_prompt_entries.insert(text.to_owned());
        } else {
            state.literal_prompt_entries.remove(text);
        }
    }
    if !state.save_prompts || !prompt_history::should_save(input) {
        return None;
    }
    prompt_history::remember(&mut state.saved_prompts, text);
    Some(Action::Effect(Effect::AppendPromptHistory(
        text.to_owned(),
        literal,
    )))
}

fn mention_query(state: &State, row: usize, start: usize) -> Option<String> {
    let cursor = state.input.cursor();
    if cursor.0 != row || cursor.1 <= start {
        return None;
    }
    let mut token = state.input.lines()[row]
        .chars()
        .skip(start)
        .take(cursor.1 - start);
    if token.next()? != '@' {
        return None;
    }
    let query: String = token.collect();
    (!query.contains(char::is_whitespace)).then_some(query)
}

fn ordered_accounts(
    model: &crate::model::Model,
    current: hl_core::AccountId,
) -> Vec<&hl_core::Account> {
    let mut accounts: Vec<_> = model.session_accounts().collect();
    if let Some(pos) = accounts.iter().position(|account| account.id == current) {
        let active = accounts.remove(pos);
        accounts.insert(0, active);
    } else if let Some(active) = model.account(current) {
        accounts.insert(0, active);
    }
    accounts
}

fn configure(cx: &UpdateCx, kind: SettingKind, title: &str) -> Vec<Action> {
    let Some(session) = cx.active_session() else {
        return Vec::new();
    };
    let items: Vec<Item> = match kind {
        SettingKind::Model => {
            let active_model = cx
                .model
                .configs
                .get(&session.id)
                .and_then(|cfg| cfg.model.as_deref());
            let mut items = Vec::new();
            for account in ordered_accounts(cx.model, session.account) {
                let Some(caps) = cx.model.capabilities.get(&account.id) else {
                    continue;
                };
                if caps.models.is_empty() {
                    continue;
                }
                let account_name = account.display_name();
                let mut detail_parts = Vec::new();
                if let Some(identity) = &account.identity {
                    if !identity.email.trim().is_empty() {
                        detail_parts.push(identity.email.trim().to_owned());
                    }
                    if let Some(plan) = identity
                        .plan
                        .as_deref()
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                    {
                        detail_parts.push(plan.to_owned());
                    }
                }
                if account.id == session.account {
                    detail_parts.push("active".to_owned());
                }
                let account_detail = detail_parts.join(" · ");
                items.push(Item::header(account_name.clone()).detail(account_detail.clone()));
                for model in &caps.models {
                    let value = if account.id == session.account {
                        model.id.clone()
                    } else {
                        format!("{}|{}", account.id, model.id)
                    };
                    let is_current =
                        account.id == session.account && active_model == Some(model.id.as_str());
                    let model_detail = if model.label != model.id {
                        model.id.clone()
                    } else {
                        String::new()
                    };
                    let search_text = format!(
                        "{} {} {} {} {}",
                        model.label,
                        model.id,
                        account_name,
                        account.provider.name(),
                        account_detail
                    );
                    items.push(
                        Item::new(value, &model.label)
                            .detail(model_detail)
                            .search(&search_text)
                            .checked(is_current),
                    );
                }
            }
            items
        }
        SettingKind::Effort => {
            let mut items = Vec::new();
            let mut seen = HashSet::new();
            for account in ordered_accounts(cx.model, session.account) {
                let Some(caps) = cx.model.capabilities.get(&account.id) else {
                    continue;
                };
                let account_name = account.display_name();
                for effort in &caps.efforts {
                    if !seen.insert(effort.clone()) {
                        continue;
                    }
                    let item = if account.id == session.account {
                        Item::new(effort, effort)
                    } else {
                        Item::new(format!("{}|{}", account.id, effort), effort)
                            .detail(account_name.clone())
                    };
                    items.push(item);
                }
            }
            items
        }
        SettingKind::Mode => cx
            .model
            .capabilities
            .get(&session.account)
            .map(|caps| {
                caps.modes
                    .iter()
                    .map(|item| Item::new(&item.id, &item.label))
                    .collect()
            })
            .unwrap_or_default(),
        SettingKind::Permission => cx
            .model
            .capabilities
            .get(&session.account)
            .map(|caps| {
                caps.permission_modes
                    .iter()
                    .map(|item| Item::new(&item.id, &item.label))
                    .collect()
            })
            .unwrap_or_default(),
    };
    if items.is_empty() {
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: format!("{title} options appear once this chat connects to its agent."),
        })];
    }
    let picker_kind = match kind {
        SettingKind::Model => Kind::Search {
            items: items.into(),
            initial: String::new(),
        },
        _ => Kind::List(items),
    };
    vec![Action::OpenPicker(Spec {
        title: title.into(),
        kind: picker_kind,
        purpose: Purpose::SessionSetting {
            session: session.id,
            kind,
        },
    })]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueuedPromptKind {
    Shell,
    SteerCommand,
    StopCommand,
    OtherSlashCommand,
    NaturalLanguage,
}

fn queued_prompt_kind(prompt: &Prompt, cx: &UpdateCx, session: SessionId) -> QueuedPromptKind {
    if !prompt.expand_shortcuts || !prompt.attachments.is_empty() {
        return QueuedPromptKind::NaturalLanguage;
    }
    let text = prompt.text.trim_start();
    if let Some(rest) = text.strip_prefix('!') {
        let command = match rest.strip_prefix('!') {
            Some(command) => command.trim(),
            None => rest.trim(),
        };
        return if command.is_empty() {
            QueuedPromptKind::NaturalLanguage
        } else {
            QueuedPromptKind::Shell
        };
    }
    let Some(command) = resolve_slash_command(text, cx, Some(session), Some(session)) else {
        return QueuedPromptKind::NaturalLanguage;
    };
    match command.id.as_str() {
        "composer.steer"
            if command
                .arg
                .as_deref()
                .is_some_and(|arg| !arg.trim().is_empty()) =>
        {
            QueuedPromptKind::SteerCommand
        }
        "turn.cancel" => QueuedPromptKind::StopCommand,
        _ => QueuedPromptKind::OtherSlashCommand,
    }
}

fn update_inner(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(command) => match command.id.as_str() {
            "composer.stash" => {
                if command
                    .target
                    .is_some_and(|target| Some(target) != cx.active)
                {
                    return Vec::new();
                }
                if command
                    .arg
                    .as_deref()
                    .is_some_and(|arg| !arg.trim().is_empty())
                {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Warning,
                        text: "composer.stash does not take arguments.".into(),
                    })];
                }
                return stash_or_restore(state);
            }
            "composer.cancelEdit" => {
                if state.editing_shared.take().is_some() {
                    reset_input(state);
                    state.attachments.clear();
                    state.last_ctrl_c = None;
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Cancelled the queued-prompt edit.".into(),
                    })];
                }
                return Vec::new();
            }
            "composer.clear" => {
                state.editing_shared = None;
                if !is_empty(state) {
                    reset_input(state);
                    state.attachments.clear();
                    state.last_ctrl_c = None;
                } else {
                    let now = cx.model.now;
                    if let Some(prev) = state.last_ctrl_c
                        && now - prev <= Duration::milliseconds(1500)
                    {
                        state.last_ctrl_c = None;
                        return vec![Action::Command(Command::new("app.quit"))];
                    }
                    state.last_ctrl_c = Some(now);
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Press Ctrl+C again to exit (or Ctrl+D).".into(),
                    })];
                }
            }
            "composer.paste" => return vec![Action::Effect(Effect::ReadClipboard)],
            "composer.pasteInline" => {
                return vec![Action::Effect(Effect::ReadClipboardInline)];
            }
            "composer.sendNext" => {
                if command
                    .target
                    .is_some_and(|target| Some(target) != cx.active)
                {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Send-next applies to the foreground composer.".into(),
                    })];
                }
                if let Some(text) = command.arg.filter(|value| !value.trim().is_empty()) {
                    return submit_arg_and_next(state, cx, text);
                }
                return submit_current_input_and_next(state, cx);
            }
            "composer.attach" => {
                let Some(raw) = command.arg.filter(|value| !value.trim().is_empty()) else {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Type a file or folder path after /attach.".into(),
                    })];
                };
                let Some(session) = command
                    .target
                    .or(cx.active)
                    .and_then(|session| cx.model.session(session))
                else {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Open a chat before attaching a file or folder.".into(),
                    })];
                };
                if !cx
                    .model
                    .capabilities
                    .get(&session.account)
                    .is_some_and(|caps| caps.mentions)
                {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Warning,
                        text: "This session does not accept file attachments.".into(),
                    })];
                }
                let paths = match shell_words::split(raw.trim()) {
                    Ok(paths) if !paths.is_empty() => paths,
                    _ => {
                        return vec![Action::Notify(Notice {
                            level: NoticeLevel::Warning,
                            text: "Could not parse that file or folder path.".into(),
                        })];
                    }
                };
                let mut resolved = Vec::with_capacity(paths.len());
                for raw in &paths {
                    let path = std::path::PathBuf::from(raw);
                    resolved.push(if path.is_absolute() {
                        path
                    } else {
                        session.cwd.join(path)
                    });
                }
                return vec![Action::Effect(Effect::ValidateAttachmentPaths {
                    session: session.id,
                    paths: resolved,
                })];
            }
            "composer.account" => {
                return vec![Action::Command(Command {
                    id: "accounts.switch".into(),
                    arg: command.arg,
                    target: command.target,
                })];
            }
            "composer.model" => {
                if let Some(arg) = command.arg.filter(|v| !v.trim().is_empty())
                    && let Some(session) = command.target.or(cx.active)
                {
                    let mut actions = Vec::new();
                    let mut model_name: Option<String> = None;
                    for token in arg.split_whitespace() {
                        if let Some(effort) = token
                            .strip_prefix("--reasoning=")
                            .or_else(|| token.strip_prefix("--effort="))
                            .or_else(|| token.strip_prefix("--thinking="))
                        {
                            actions.push(Action::Effect(Effect::Engine(
                                EngineCommand::SetSessionConfig {
                                    session,
                                    setting: SessionSetting::Effort(effort.to_owned()),
                                },
                            )));
                        } else if let Some(speed) = token.strip_prefix("--speed=") {
                            let fast = matches!(
                                speed.to_ascii_lowercase().as_str(),
                                "fast" | "on" | "true" | "1"
                            );
                            actions.push(Action::Effect(Effect::Engine(
                                EngineCommand::SetSessionConfig {
                                    session,
                                    setting: SessionSetting::Fast(fast),
                                },
                            )));
                        } else if model_name.is_none() {
                            model_name = Some(token.to_owned());
                        }
                    }
                    if let Some(model) = model_name {
                        actions.push(Action::Effect(Effect::Engine(
                            EngineCommand::SetSessionConfig {
                                session,
                                setting: SessionSetting::Model(model),
                            },
                        )));
                    }
                    if !actions.is_empty() {
                        return actions;
                    }
                }
                return configure(cx, SettingKind::Model, "Model");
            }
            "composer.cycleModelForward" | "composer.cycleModelBackward" => {
                let forward = command.id == "composer.cycleModelForward";
                return cycle_model(state, cx, forward);
            }
            "composer.scopedModels" => {
                state.slash = None;
                state.modal = Some(Modal::ScopedModels { cursor: 0 });
            }
            "composer.effort" => {
                if let Some(arg) = command.arg.filter(|v| !v.trim().is_empty())
                    && let Some(session) = command.target.or(cx.active)
                {
                    return vec![Action::Effect(Effect::Engine(
                        EngineCommand::SetSessionConfig {
                            session,
                            setting: SessionSetting::Effort(arg.trim().to_owned()),
                        },
                    ))];
                }
                return configure(cx, SettingKind::Effort, "Reasoning level");
            }
            "composer.effortUp" => return step_effort(cx, 1, false),
            "composer.effortDown" => return step_effort(cx, -1, false),
            "composer.cycleEffort" => return step_effort(cx, 1, true),
            "composer.mode" => return configure(cx, SettingKind::Mode, "Interaction mode"),
            "composer.plan" => {
                if let Some(session) = command.target.or(cx.active) {
                    let mut actions = vec![
                        Action::Effect(Effect::Engine(EngineCommand::SetSessionConfig {
                            session,
                            setting: SessionSetting::Mode("plan".into()),
                        })),
                        Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: "Switched to plan mode.".into(),
                        }),
                    ];
                    if let Some(prompt) = command.arg.filter(|v| !v.trim().is_empty()) {
                        actions.push(Action::SubmitPrompt {
                            session,
                            text: prompt.trim().to_owned(),
                            attachments: Vec::new(),
                        });
                    }
                    return actions;
                }
            }
            "composer.cycleMode" => {
                if let Some(session) = cx.active_session()
                    && let Some(caps) = cx.model.capabilities.get(&session.account)
                    && !caps.modes.is_empty()
                {
                    let current = cx
                        .model
                        .configs
                        .get(&session.id)
                        .and_then(|cfg| cfg.mode.as_deref());
                    let next_idx = current
                        .and_then(|cur| caps.modes.iter().position(|m| m.id == cur))
                        .map_or(0, |i| (i + 1) % caps.modes.len());
                    let next = caps.modes[next_idx].id.clone();
                    return vec![
                        Action::Effect(Effect::Engine(EngineCommand::SetSessionConfig {
                            session: session.id,
                            setting: SessionSetting::Mode(next.clone()),
                        })),
                        Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: format!("Interaction mode: {next}"),
                        }),
                    ];
                }
            }
            "composer.permission" => {
                if let Some(arg) = command.arg.filter(|v| !v.trim().is_empty())
                    && let Some(session) = command.target.or(cx.active)
                {
                    let first = arg.split_whitespace().next().unwrap_or(arg.trim());
                    return vec![Action::Effect(Effect::Engine(
                        EngineCommand::SetSessionConfig {
                            session,
                            setting: SessionSetting::Permission(first.to_owned()),
                        },
                    ))];
                }
                return configure(cx, SettingKind::Permission, "Permission mode");
            }
            "composer.fast" => {
                if let Some(session) = command.target.or(cx.active) {
                    let current = cx.model.configs.get(&session).is_some_and(|cfg| cfg.fast);
                    let next = !current;
                    return vec![
                        Action::Effect(Effect::Engine(EngineCommand::SetSessionConfig {
                            session,
                            setting: SessionSetting::Fast(next),
                        })),
                        Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: if next {
                                "Fast mode enabled.".into()
                            } else {
                                "Fast mode disabled.".into()
                            },
                        }),
                    ];
                }
            }
            "composer.vim" => {
                state.vim_enabled = !state.vim_enabled;
                state.vim_mode = if state.vim_enabled {
                    VimMode::Normal
                } else {
                    VimMode::Insert
                };
                state.vim_pending = None;
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: if state.vim_enabled {
                            "Vim mode enabled (Esc for NORMAL, i for INSERT).".into()
                        } else {
                            "Vim mode disabled.".into()
                        },
                    }),
                ];
            }
            "composer.statusline" => {
                if let Some(arg) = command.arg.filter(|v| !v.trim().is_empty()) {
                    let trimmed = arg.trim();
                    if trimmed == "--clear" {
                        state.status_line = Some(Vec::new());
                        return vec![
                            Action::Effect(Effect::SavePrefs),
                            Action::Notify(Notice {
                                level: NoticeLevel::Info,
                                text: "Cleared status line items.".into(),
                            }),
                        ];
                    }
                    if trimmed == "--reset" {
                        state.status_line = None;
                        return vec![
                            Action::Effect(Effect::SavePrefs),
                            Action::Notify(Notice {
                                level: NoticeLevel::Info,
                                text: "Restored default status line items.".into(),
                            }),
                        ];
                    }
                    let items: Vec<String> = trimmed
                        .split_whitespace()
                        .filter(|id| STATUSLINE_ITEMS.iter().any(|(known, _)| known == id))
                        .map(str::to_owned)
                        .collect();
                    if !items.is_empty() {
                        state.status_line = Some(items);
                        return vec![
                            Action::Effect(Effect::SavePrefs),
                            Action::Notify(Notice {
                                level: NoticeLevel::Info,
                                text: "Updated status line items.".into(),
                            }),
                        ];
                    }
                }
                state.slash = None;
                state.modal = Some(Modal::StatusLine { cursor: 0 });
            }
            "composer.presets" => {
                if let Some(arg) = command.arg.filter(|v| !v.trim().is_empty())
                    && let Ok(slot) = arg.trim().parse::<usize>()
                    && slot >= 1
                    && let Some(preset) = state.presets.get(slot - 1).cloned()
                {
                    return apply_preset(state, preset, cx, command.target);
                }
                state.slash = None;
                state.modal = Some(Modal::Presets { cursor: 0 });
            }
            "composer.saveTemplate" => {
                let target = command.target.or(cx.active);
                let foreground = target == cx.active;
                let arg = command.arg.unwrap_or_default();
                let (name, body) = match arg.split_once('\n') {
                    Some((name, body)) => (name.trim(), body.trim_start_matches(['\r', '\n'])),
                    None => (arg.trim(), ""),
                };
                let body = Some(body.trim_end())
                    .filter(|body| !body.trim().is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        Some(state.input.lines().join("\n"))
                            .filter(|text| foreground && !text.trim().is_empty())
                            .map(|text| text.trim_end().to_owned())
                    })
                    .or_else(|| {
                        target
                            .and_then(|session| cx.model.transcripts.get(&session))
                            .and_then(|transcript| transcript.user_messages().next())
                            .filter(|text| !text.trim().is_empty() && text.trim() != "[attachment]")
                            .map(|text| text.trim_end().to_owned())
                    });
                let Some(body) = body else {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Type the template text first, or put it under the /save-template line with Alt+Enter.".into(),
                    })];
                };
                if name.is_empty() {
                    state.slash = None;
                    state.pending_template = Some(body);
                    return vec![Action::OpenPicker(Spec {
                        title: "Save prompt template as".into(),
                        kind: Kind::Input {
                            initial: String::new(),
                        },
                        purpose: Purpose::Module {
                            owner: "composer",
                            tag: "template_name".into(),
                        },
                    })];
                }
                return save_template(state, name, body);
            }
            "composer.template" | "composer.deleteTemplate" => {
                let delete = command.id == "composer.deleteTemplate";
                state.slash = None;
                if state.templates.is_empty() {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "No prompt templates yet. Save the input with /save-template <name>."
                            .into(),
                    })];
                }
                let query = command.arg.as_deref().map(str::trim).unwrap_or("");
                let background = command.target.filter(|session| Some(*session) != cx.active);
                if let Some(index) = find_template(&state.templates, query) {
                    return if delete {
                        delete_template(state, index)
                    } else {
                        insert_template(state, index, background)
                    };
                }
                if background.is_some() {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: format!("No prompt template named \"{query}\"."),
                    })];
                }
                let items: Vec<_> = state
                    .templates
                    .iter()
                    .map(|template| {
                        let preview = template
                            .text
                            .lines()
                            .find(|line| !line.trim().is_empty())
                            .unwrap_or("");
                        Item::new(template.name.clone(), template.name.clone()).detail(preview)
                    })
                    .collect();
                return vec![Action::OpenPicker(Spec {
                    title: if delete {
                        "Delete prompt template".into()
                    } else {
                        "Insert prompt template".into()
                    },
                    kind: Kind::Search {
                        items: items.into_iter().collect(),
                        initial: query.to_owned(),
                    },
                    purpose: Purpose::Module {
                        owner: "composer",
                        tag: if delete {
                            "delete_template"
                        } else {
                            "template"
                        }
                        .into(),
                    },
                })];
            }
            "composer.searchHistory" => {
                let mut unique = HashSet::new();
                state.history_entry_sources.clear();
                let seen: Vec<String> =
                    cx.active_transcript()
                        .into_iter()
                        .flat_map(|transcript| transcript.user_messages().map(|text| (true, text)))
                        .chain(
                            state
                                .saved_prompts
                                .iter()
                                .rev()
                                .map(|text| (false, text.as_str())),
                        )
                        .chain(cx.model.transcripts.values().flat_map(|transcript| {
                            transcript.user_messages().map(|text| (true, text))
                        }))
                        .filter(|(_, text)| unique.insert(*text))
                        .map(|(transcript_source, text)| {
                            state
                                .history_entry_sources
                                .insert(text.to_owned(), transcript_source);
                            text.to_owned()
                        })
                        .collect();
                if seen.is_empty() {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "No previous prompts to search yet.".into(),
                    })];
                }
                let items: Vec<Item> = seen
                    .into_iter()
                    .map(|prompt| {
                        let first = prompt.lines().next().unwrap_or(&prompt).to_owned();
                        Item::new(prompt, first)
                    })
                    .collect();
                return vec![Action::OpenPicker(Spec {
                    title: "Reverse search prompt history (Ctrl+R/Ctrl+S)".into(),
                    kind: Kind::Search {
                        items: items.into(),
                        initial: String::new(),
                    },
                    purpose: Purpose::Module {
                        owner: "composer",
                        tag: "history".into(),
                    },
                })];
            }
            "composer.clearHistory" => {
                state.saved_prompts.clear();
                return vec![
                    Action::Effect(Effect::ClearPromptHistory),
                    Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Cleared saved prompt history.".into(),
                    }),
                ];
            }
            "composer.togglePromptHistory" => {
                state.save_prompts = !state.save_prompts;
                let mut actions = vec![Action::Effect(Effect::SavePrefs)];
                let text = if state.save_prompts {
                    actions.push(Action::Effect(Effect::LoadPromptHistory));
                    "Prompts you send are saved to this profile's history."
                } else {
                    state.saved_prompts.clear();
                    "Prompts are no longer saved. Clear saved prompt history to delete earlier ones."
                };
                actions.push(Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: text.into(),
                }));
                return actions;
            }
            "composer.externalEditor" => {
                let initial = state.input.lines().join("\n");
                return vec![Action::Effect(Effect::EditInExternalEditor { initial })];
            }
            "composer.steer" => {
                if let Some(session) = command.target {
                    let Some(text) = command.arg.filter(|v| !v.trim().is_empty()) else {
                        return vec![Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: "Type a message after /steer to steer the running turn.".into(),
                        })];
                    };
                    return vec![if cx.model.turn_running(session) {
                        Action::SteerTurn {
                            session,
                            text,
                            attachments: Vec::new(),
                        }
                    } else {
                        Action::SubmitPrompt {
                            session,
                            text,
                            attachments: Vec::new(),
                        }
                    }];
                }
                let text = command
                    .arg
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| state.input.lines().join("\n").trim().to_owned());
                if text.is_empty() && state.attachments.is_empty() {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Type a message after /steer to steer the running turn.".into(),
                    })];
                }
                return steer(state, cx, text);
            }
            "composer.queue" => {
                if let Some(session) = command.target {
                    let Some(text) = command.arg.filter(|v| !v.trim().is_empty()) else {
                        return queue_overview(state, command.target);
                    };
                    let prompt = Prompt {
                        text,
                        attachments: Vec::new(),
                        expand_shortcuts: true,
                    };
                    return enqueue_prompt(state, cx, session, prompt);
                }
                let text = command
                    .arg
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| state.input.lines().join("\n").trim().to_owned());
                if text.is_empty() && state.attachments.is_empty() {
                    return queue_overview(state, cx.active);
                }
                return enqueue_with_shortcuts(state, cx, text, !state.suppress_input_shortcuts);
            }
            "composer.queueInspect" => {
                return queue_overview(state, command.target.or(cx.active));
            }
            "composer.queueMove" => {
                return move_queued(state, command.target.or(cx.active), command.arg);
            }
            "composer.queueRemove" => {
                return remove_queued(state, command.target.or(cx.active), command.arg);
            }
            "composer.queueEdit" => {
                return edit_queued(state, command.target.or(cx.active), command.arg);
            }
            "composer.research" => {
                let topic = if command.target.is_some() {
                    command.arg.filter(|value| !value.trim().is_empty())
                } else {
                    Some(
                        command
                            .arg
                            .filter(|value| !value.trim().is_empty())
                            .unwrap_or_else(|| state.input.lines().join("\n").trim().to_owned()),
                    )
                };
                let Some(topic) = topic.filter(|topic| !topic.is_empty()) else {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Type a topic after /research.".into(),
                    })];
                };
                let text = format!(
                    "Research this topic rigorously: {topic}\n\nProduce a streamlined research brief. Use LaTeX for mathematical notation whenever it clarifies the result, and use Mermaid diagrams for important relationships, workflows, or architectures. Include key findings, evidence or citations when available, trade-offs, open questions, and concrete next steps."
                );
                if let Some(session) = command.target {
                    return vec![submit(
                        session,
                        Prompt {
                            text,
                            attachments: Vec::new(),
                            expand_shortcuts: true,
                        },
                    )];
                }
                return send_with_shortcuts(state, cx, text, true);
            }
            "composer.steerQueued" => {
                let Some(session) = command.target.or(cx.active) else {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Open a chat before sending queued follow-ups.".into(),
                    })];
                };
                if let Some(entry) = state
                    .shared_queues
                    .get(&session)
                    .and_then(|entries| entries.first())
                    .cloned()
                {
                    if entry.kind != TurnQueueKind::Prompt {
                        return vec![Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: "Only queued prompts can steer the running turn.".into(),
                        })];
                    }
                    let can_steer = cx
                        .model
                        .session(session)
                        .and_then(|meta| cx.model.capabilities.get(&meta.account))
                        .is_some_and(|caps| caps.steer);
                    if !can_steer {
                        return vec![Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: "This provider cannot interrupt the running turn.".into(),
                        })];
                    }
                    if let Some(entries) = state.shared_queues.get_mut(&session)
                        && entries.first().is_some_and(|first| first.id == entry.id)
                    {
                        entries.remove(0);
                        if entries.is_empty() {
                            state.shared_queues.remove(&session);
                        }
                    }
                    return vec![Action::Effect(Effect::Engine(
                        EngineCommand::SteerQueuedPrompt {
                            session,
                            id: entry.id,
                        },
                    ))];
                }
                let Some(queue) = state.queues.get_mut(&session) else {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "No queued follow-up to send.".into(),
                    })];
                };
                if queue.front().is_none() {
                    state.queues.remove(&session);
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "No queued follow-up to send.".into(),
                    })];
                }
                if !cx.model.turn_running(session) {
                    let prompt = queue.pop_front().unwrap();
                    if queue.is_empty() {
                        state.queues.remove(&session);
                    }
                    return dispatch_prompt(state, session, prompt, cx);
                }
                let kind = queued_prompt_kind(queue.front().unwrap(), cx, session);
                let can_steer = cx
                    .model
                    .session(session)
                    .and_then(|meta| cx.model.capabilities.get(&meta.account))
                    .is_some_and(|caps| caps.steer);
                match kind {
                    QueuedPromptKind::Shell | QueuedPromptKind::StopCommand => {
                        let prompt = queue.pop_front().unwrap();
                        if queue.is_empty() {
                            state.queues.remove(&session);
                        }
                        return dispatch_prompt(state, session, prompt, cx);
                    }
                    QueuedPromptKind::SteerCommand if can_steer => {
                        let prompt = queue.pop_front().unwrap();
                        if queue.is_empty() {
                            state.queues.remove(&session);
                        }
                        return dispatch_prompt(state, session, prompt, cx);
                    }
                    QueuedPromptKind::NaturalLanguage if can_steer => {
                        let mut prompt = queue.pop_front().unwrap();
                        if queue.is_empty() {
                            state.queues.remove(&session);
                        }
                        if prompt.expand_shortcuts
                            && !prompt.attachments.is_empty()
                            && let Some(expanded) =
                                expand_project_prompt(prompt.text.trim(), cx, session)
                        {
                            prompt.text = expanded;
                            prompt.expand_shortcuts = false;
                        }
                        return vec![Action::SteerTurn {
                            session,
                            text: prompt.text,
                            attachments: prompt.attachments,
                        }];
                    }
                    QueuedPromptKind::SteerCommand | QueuedPromptKind::NaturalLanguage => {
                        return vec![Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: "This provider cannot interrupt the running turn.".into(),
                        })];
                    }
                    QueuedPromptKind::OtherSlashCommand => {
                        return vec![Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: "That queued command will run when the current turn finishes."
                                .into(),
                        })];
                    }
                }
            }
            "composer.popQueued" => {
                if let Some(session) = cx.active {
                    if let Some(queue) = state.queues.get_mut(&session)
                        && let Some(prompt) = queue.pop_back()
                    {
                        if queue.is_empty() {
                            state.queues.remove(&session);
                        }
                        state.input = TextArea::default();
                        state.input.insert_str(&prompt.text);
                        state.attachments = prompt.attachments;
                        state.suppress_input_shortcuts = !prompt.expand_shortcuts;
                        return vec![Action::Focus(Focus::Composer)];
                    }
                    if let Some(entry) = state
                        .shared_queues
                        .get(&session)
                        .and_then(|entries| entries.last())
                        .cloned()
                    {
                        return restore_shared_prompt(state, session, entry);
                    }
                }
            }
            "composer.mention" => {
                if let Some(session) = cx.active_session()
                    && cx
                        .model
                        .capabilities
                        .get(&session.account)
                        .is_some_and(|caps| caps.mentions)
                {
                    let cursor = state.input.cursor();
                    if cursor.1.checked_sub(1).is_none_or(|before| {
                        state.input.lines()[cursor.0].chars().nth(before) != Some('@')
                    }) {
                        state.input.insert_char('@');
                    }
                    let cursor = state.input.cursor();
                    state.mention_request = Some((session.id, cursor.0, cursor.1 - 1));
                    if let Some(arg) = command.arg.filter(|v| !v.trim().is_empty()) {
                        state.input.insert_str(arg.trim());
                    }
                    return vec![
                        Action::Focus(Focus::Composer),
                        Action::Effect(Effect::ListProjectFiles {
                            session: session.id,
                            cwd: session.cwd.clone(),
                        }),
                    ];
                }
            }
            "composer.slash" => {
                if let Some(name) = command.arg {
                    let raw = name.clone();
                    let (name, args) = match name.split_once(char::is_whitespace) {
                        Some((name, args)) => (name, args.trim()),
                        None => (name.as_str(), ""),
                    };
                    let project = command
                        .target
                        .or(cx.active)
                        .and_then(|session| cx.model.prompt_commands.get(&session))
                        .into_iter()
                        .flatten()
                        .find(|entry| entry.name.eq_ignore_ascii_case(name));
                    let text = if let Some(project) = project {
                        let mut text = if project.prompt.contains("$ARGUMENTS") {
                            project.prompt.replace("$ARGUMENTS", args)
                        } else if args.is_empty() {
                            project.prompt.clone()
                        } else {
                            format!("{}\n\n{args}", project.prompt)
                        };
                        if text.ends_with('\n') {
                            text.pop();
                        }
                        text
                    } else {
                        format!("/{raw}")
                    };
                    if let Some(session) = command.target {
                        if text.trim().is_empty() {
                            return Vec::new();
                        }
                        return vec![submit(
                            session,
                            Prompt {
                                text,
                                attachments: Vec::new(),
                                expand_shortcuts: project.is_none(),
                            },
                        )];
                    }
                    if text.trim().is_empty() && state.attachments.is_empty() {
                        return Vec::new();
                    }
                    return send_with_shortcuts(state, cx, text, project.is_none());
                }
                if is_empty(state) {
                    state.input.insert_char('/');
                    state.slash = Some(0);
                    return vec![Action::Focus(Focus::Composer)];
                }
            }
            _ => {}
        },
        Msg::SessionChanged => {
            if state.session != cx.active {
                let draft = Draft {
                    input: std::mem::take(&mut state.input),
                    attachments: std::mem::take(&mut state.attachments),
                    history: state.history.take(),
                    suppress_input_shortcuts: state.suppress_input_shortcuts,
                    editing_shared: state.editing_shared.take(),
                };
                state.suppress_input_shortcuts = false;
                if let Some(session) = state.session
                    && (!draft.input.is_empty()
                        || !draft.attachments.is_empty()
                        || draft.history.is_some()
                        || draft.editing_shared.is_some())
                {
                    state.drafts.insert(session, draft);
                }
                state.session = cx.active;
                state.editing_shared = None;
                if let Some(session) = state.session
                    && let Some(draft) = state.drafts.remove(&session)
                {
                    state.input = draft.input;
                    state.attachments = draft.attachments;
                    state.history = draft.history;
                    state.suppress_input_shortcuts = draft.suppress_input_shortcuts;
                    state.editing_shared = draft.editing_shared;
                }
            }
            state.slash = None;
            state.modal = None;
            state.mention_request = None;
        }
        Msg::SessionReplaced { old, new } => {
            if let Some(queue) = state.queues.remove(&old) {
                state.queues.insert(new, queue);
            }
            if let Some(entries) = state.shared_queues.remove(&old) {
                state.shared_queues.insert(new, entries);
            }
            if state.host_drain_pending.remove(&old) {
                state.host_drain_pending.insert(new);
            }
            if let Some(cancelled) = state.cancelled_shared.remove(&old) {
                state.cancelled_shared.insert(new, cancelled);
            }
            migrate_queue_payload_keys(&mut state.shared_payloads, old, new);
            migrate_queue_payload_keys(&mut state.pending_shared_payloads, old, new);
            migrate_owned_queue_keys(&mut state.owned_shared, old, new);
            if let Some(edit) = &mut state.editing_shared
                && edit.key.0 == old
            {
                edit.key.0 = new;
            }
            for draft in state.drafts.values_mut() {
                if let Some(edit) = &mut draft.editing_shared
                    && edit.key.0 == old
                {
                    edit.key.0 = new;
                }
            }
            if let Some((owner, _)) = &mut state.queue_action
                && *owner == old
            {
                *owner = new;
            }
            if let Some(draft) = state.drafts.remove(&old) {
                state.drafts.insert(new, draft);
            }
            if let Some(dismissed) = state.dismissed_suggestions.remove(&old) {
                state.dismissed_suggestions.insert(new, dismissed);
            }
            if state.session == Some(old) {
                state.session = Some(new);
            }
            if let Some((session, row, column)) = state.mention_request
                && session == old
            {
                state.mention_request = Some((new, row, column));
            }
        }
        Msg::PromptSuggestion {
            session,
            suggestion,
        } => {
            let clear = match (&suggestion, state.dismissed_suggestions.get(&session)) {
                (None, Some(_)) => true,
                (Some(suggestion), Some(dismissed)) => suggestion != dismissed,
                _ => false,
            };
            if clear {
                state.dismissed_suggestions.remove(&session);
            }
        }
        Msg::SessionRemoved(session) => {
            state.queues.remove(&session);
            state.dismissed_suggestions.remove(&session);
            state.shared_queues.remove(&session);
            state
                .shared_payloads
                .retain(|(owner, _), _| *owner != session);
            state
                .pending_shared_payloads
                .retain(|(owner, _), _| *owner != session);
            state.owned_shared.retain(|(owner, _)| *owner != session);
            if state
                .queue_action
                .is_some_and(|(owner, _)| owner == session)
            {
                state.queue_action = None;
            }
            if state
                .editing_shared
                .is_some_and(|edit| edit.key.0 == session)
            {
                state.editing_shared = None;
            }
            state.host_drain_pending.remove(&session);
            state.cancelled_shared.remove(&session);
            state.drafts.remove(&session);
            if state.session == Some(session) {
                reset_input(state);
                state.attachments.clear();
                state.session = None;
            }
        }
        Msg::Files { session, paths }
            if cx.active == Some(session)
                && let Some((requested, row, start)) = state.mention_request
                && requested == session =>
        {
            let Some(initial) = mention_query(state, row, start) else {
                state.mention_request = None;
                return Vec::new();
            };
            let projects = cx.model.projects().map(|project| {
                let root = project.root.to_string_lossy().into_owned();
                Item::new(root.clone(), project.name.clone())
                    .detail(format!("Project folder · {root}"))
            });
            let files = paths.into_iter().map(|path| Item::new(path.clone(), path));
            return vec![Action::OpenPicker(Spec {
                title: "Mention a project file".into(),
                kind: Kind::Search {
                    items: projects.chain(files).collect::<Vec<_>>().into(),
                    initial,
                },
                purpose: Purpose::Module {
                    owner: "composer",
                    tag: "mention".into(),
                },
            })];
        }
        Msg::StashRestoreReady {
            entry,
            images,
            missing,
        } => return finish_restore_stash(state, entry, images, missing),
        Msg::Files { .. } => {}
        Msg::ValidatedAttachments {
            session,
            existing,
            missing,
        } if cx.active == Some(session) => {
            let count = existing.len();
            state
                .attachments
                .extend(existing.into_iter().map(Attachment::File));
            if missing.is_empty() {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Success,
                    text: if count == 1 {
                        "Attached 1 path.".into()
                    } else {
                        format!("Attached {count} paths.")
                    },
                })];
            }
            let missing = missing
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return vec![Action::Notify(Notice {
                level: NoticeLevel::Warning,
                text: if count == 0 {
                    format!("Attachment path does not exist: {missing}")
                } else {
                    format!("Attached {count} paths; missing: {missing}")
                },
            })];
        }
        Msg::ValidatedAttachments { .. } => {}
        Msg::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
            if let Some(selected) = state.slash {
                let entries = slash_entries(
                    slash_query(state).unwrap_or(""),
                    cx.model,
                    cx.active,
                    cx.commands,
                    cx.keymap,
                );
                let panel = slash_bounds(cx.layout, entries.len());
                let inner = panel.inner(Margin::new(1, 1));
                if ui::contains(inner, mouse.column, mouse.row) {
                    let index = slash_start(selected, inner) + usize::from(mouse.row - inner.y);
                    return choose_slash(state, entries, index);
                }
                state.slash = None;
            }
            let Some(area) = [cx.layout.controls, cx.layout.footer]
                .into_iter()
                .find(|area| ui::contains(*area, mouse.column, mouse.row))
            else {
                return Vec::new();
            };
            return bar(
                state,
                cx.model,
                cx.active,
                cx.focus,
                area,
                cx.usage_show_remaining,
            )
            .into_iter()
            .find(|chip| chip.clickable() && (chip.x..chip.x + chip.width).contains(&mouse.column))
            .map(|chip| Action::Command(Command::new(chip.command)))
            .into_iter()
            .collect();
        }
        Msg::Picked { tag, value }
            if tag == "mention"
                && let Some((id, row, start)) = state.mention_request.take()
                && let Some(session) = cx.active_session().filter(|session| session.id == id)
                && let Some(query) = mention_query(state, row, start) =>
        {
            let path = PathBuf::from(&value);
            if !path.has_root() {
                state
                    .attachments
                    .push(Attachment::File(session.cwd.join(path)));
            }
            state
                .input
                .move_cursor(CursorMove::Jump(row as u16, (start + 1) as u16));
            state.input.delete_str(query.chars().count());
            let value = if value.contains(char::is_whitespace) {
                format!("\"{value}\" ")
            } else {
                format!("{value} ")
            };
            state.input.insert_str(value);
        }
        Msg::PromptHistoryLoaded(entries) => {
            if state.save_prompts {
                let current = std::mem::take(&mut state.saved_prompts);
                let current_literals = state.literal_prompt_entries.clone();
                for entry in &entries {
                    prompt_history::remember(&mut state.saved_prompts, &entry.text);
                    if entry.literal {
                        state.literal_prompt_entries.insert(entry.text.clone());
                    } else {
                        state.literal_prompt_entries.remove(&entry.text);
                    }
                }
                for text in &current {
                    prompt_history::remember(&mut state.saved_prompts, text);
                    if current_literals.contains(text) {
                        state.literal_prompt_entries.insert(text.clone());
                    } else {
                        state.literal_prompt_entries.remove(text);
                    }
                }
            }
        }
        Msg::Picked { tag, value } if tag == "queue" => {
            if let Some((session, selection)) = parse_queue_selection(&value) {
                return open_queue_actions(state, session, selection);
            }
        }
        Msg::Picked { tag, value } if tag == "queue_action" => {
            if let Some((session, selection)) = state.queue_action.take() {
                return run_queue_action(state, session, selection, &value);
            }
        }
        Msg::Picked { tag, value } if tag == "prompt_stash" => {
            if let Ok(index) = value.parse::<usize>() {
                return restore_stash(state, index);
            }
        }
        Msg::Picked { tag, value } if tag == "history" => {
            let transcript_source = state
                .history_entry_sources
                .get(&value)
                .copied()
                .unwrap_or(false);
            state.input = TextArea::default();
            state.input.insert_str(&value);
            state.suppress_input_shortcuts =
                prompt_is_literal(state, cx, &value, transcript_source);
            return vec![Action::Focus(Focus::Composer)];
        }
        Msg::Picked { tag, value } if tag == "template_name" => {
            if let Some(body) = state.pending_template.take()
                && !value.trim().is_empty()
            {
                return save_template(state, &value, body);
            }
        }
        Msg::Picked { tag, value } if tag == "template" || tag == "delete_template" => {
            if let Some(index) = find_template(&state.templates, &value) {
                return if tag == "template" {
                    insert_template(state, index, None)
                } else {
                    delete_template(state, index)
                };
            }
        }
        Msg::Picked { tag, value } if tag == "preset_prompt" && !value.trim().is_empty() => {
            let prompt = value.trim().to_owned();
            let name: String = prompt.chars().take(28).collect();
            state.presets.push(Preset {
                name,
                prompt: Some(prompt),
                model: None,
                effort: None,
                mode: None,
                permission: None,
                fast: false,
            });
            return vec![
                Action::Effect(Effect::SavePrefs),
                Action::Notify(Notice {
                    level: NoticeLevel::Success,
                    text: "Saved prompt preset.".into(),
                }),
            ];
        }
        Msg::InsertText(text) => {
            state.input.insert_str(&text);
            return vec![Action::Focus(Focus::Composer)];
        }
        Msg::AppendQuote(block) => {
            let normalized = block.replace("\r\n", "\n").replace('\r', "\n");
            let existing = state.input.lines().join("\n");
            state.input.move_cursor(CursorMove::Bottom);
            state.input.move_cursor(CursorMove::End);
            if !existing.is_empty() {
                if existing.ends_with("\n\n") {
                    // Already separated by a blank line.
                } else if existing.ends_with('\n') {
                    state.input.insert_str("\n");
                } else {
                    state.input.insert_str("\n\n");
                }
            }
            state.input.insert_str(&normalized);
            state.slash = None;
            let trimmed = existing.trim_start();
            let is_plan = trimmed
                .get(..5)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("/plan"))
                && trimmed
                    .get(5..)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace));
            if trimmed.starts_with('!') || (trimmed.starts_with('/') && !is_plan) {
                state.suppress_input_shortcuts = true;
            }
            return vec![Action::Focus(Focus::Composer)];
        }
        Msg::SetText(text) => {
            reset_input(state);
            state
                .input
                .insert_str(text.replace("\r\n", "\n").replace('\r', "\n"));
            return vec![Action::Focus(Focus::Composer)];
        }
        Msg::ExternalEdited(text) => {
            state.input = TextArea::default();
            state
                .input
                .insert_str(text.replace("\r\n", "\n").replace('\r', "\n"));
            return vec![Action::Focus(Focus::Composer)];
        }
        Msg::Mouse(_) | Msg::Picked { .. } => {}
        Msg::Attach(attachment) => {
            let capabilities = cx
                .active_session()
                .and_then(|session| cx.model.capabilities.get(&session.account));
            let (supported, kind) = match &attachment {
                Attachment::Image { .. } => {
                    (capabilities.is_some_and(|caps| caps.images), "images")
                }
                Attachment::File(_) => (
                    capabilities.is_some_and(|caps| caps.mentions),
                    "file attachments",
                ),
            };
            if !supported {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Warning,
                    text: format!("This session does not accept {kind}."),
                })];
            }
            state.attachments.push(attachment);
        }
        Msg::Paste(text) => {
            state
                .input
                .insert_str(text.replace("\r\n", "\n").replace('\r', "\n"));
            state.slash = None;
        }
        Msg::LargePaste { path, bytes } => {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "pasted text".into());
            state.attachments.push(Attachment::File(path));
            state.slash = None;
            return vec![Action::Notify(Notice {
                level: NoticeLevel::Info,
                text: format!(
                    "Large paste attached as {name} ({}). Use Ctrl+Alt+V to paste inline.",
                    format_size(bytes)
                ),
            })];
        }
        Msg::TurnQueueSnapshot { entries } => {
            let conflicted_sessions: HashSet<_> = entries
                .iter()
                .filter_map(|(session, entries)| {
                    shared_edit_conflicts_with_entries(state, *session, entries).then_some(*session)
                })
                .collect();
            let mut visible = HashSet::new();
            let mut queues = HashMap::new();
            for (session, entries) in entries {
                if entries.is_empty() {
                    continue;
                }
                for entry in &entries {
                    if let Some(prompt) = state.pending_shared_payloads.remove(&(session, entry.id))
                    {
                        state.shared_payloads.insert((session, entry.id), prompt);
                    }
                    visible.insert((session, entry.id));
                }
                queues.insert(session, entries);
            }
            state.shared_payloads.retain(|key, _| visible.contains(key));
            state.owned_shared.retain(|key| {
                visible.contains(key) || state.pending_shared_payloads.contains_key(key)
            });
            if state
                .editing_shared
                .is_some_and(|edit| !visible.contains(&edit.key))
            {
                state.editing_shared = None;
            }
            state.shared_queues = queues;
            discard_stale_shared_payloads(state);
            let ready: Vec<_> = state
                .host_drain_pending
                .iter()
                .copied()
                .filter(|session| !state.shared_queues.contains_key(session))
                .collect();
            let mut actions = Vec::new();
            for session in ready {
                state.host_drain_pending.remove(&session);
                actions.extend(drain_local_queue(state, cx, session));
            }
            if let Some(edit) = &mut state.editing_shared
                && conflicted_sessions.contains(&edit.key.0)
            {
                edit.conflicted = true;
                actions.push(shared_edit_conflict_action());
            }
            return actions;
        }
        Msg::TurnQueue { session, entries } => {
            let editing_conflict = shared_edit_conflicts_with_entries(state, session, &entries);
            for entry in &entries {
                if let Some(prompt) = state.pending_shared_payloads.remove(&(session, entry.id)) {
                    state.shared_payloads.insert((session, entry.id), prompt);
                }
            }
            let visible: HashSet<QueuePayloadKey> =
                entries.iter().map(|entry| (session, entry.id)).collect();
            state
                .shared_payloads
                .retain(|key, _| key.0 != session || visible.contains(key));
            state.owned_shared.retain(|key| {
                key.0 != session
                    || visible.contains(key)
                    || state.pending_shared_payloads.contains_key(key)
            });
            if state
                .editing_shared
                .is_some_and(|edit| edit.key.0 == session && !visible.contains(&edit.key))
            {
                state.editing_shared = None;
            }
            let mut actions = Vec::new();
            if entries.is_empty() {
                state.shared_queues.remove(&session);
                if state.host_drain_pending.remove(&session) {
                    actions.extend(drain_local_queue(state, cx, session));
                }
            } else {
                state.shared_queues.insert(session, entries);
            }
            if editing_conflict
                && state
                    .editing_shared
                    .is_some_and(|edit| edit.key.0 == session)
            {
                if let Some(edit) = &mut state.editing_shared {
                    edit.conflicted = true;
                }
                actions.push(shared_edit_conflict_action());
            }
            return actions;
        }
        Msg::TurnQueueChanges { session, changes } => {
            let editing_conflict = changes.iter().any(|change| {
                let TurnQueueChange::Enqueued { entry } = change else {
                    return false;
                };
                state
                    .editing_shared
                    .is_some_and(|edit| edit.key == (session, entry.id))
                    && state
                        .shared_queues
                        .get(&session)
                        .and_then(|entries| entries.iter().find(|current| current.id == entry.id))
                        .is_some_and(|current| current != entry)
            });
            for change in &changes {
                match change {
                    TurnQueueChange::Enqueued { entry } => {
                        if let Some(prompt) =
                            state.pending_shared_payloads.remove(&(session, entry.id))
                        {
                            state.shared_payloads.insert((session, entry.id), prompt);
                        }
                    }
                    TurnQueueChange::Removed { id } | TurnQueueChange::Settled { id } => {
                        state.pending_shared_payloads.remove(&(session, *id));
                    }
                    TurnQueueChange::Moved { .. } => {}
                }
            }
            let (empty, visible) = {
                let entries = state.shared_queues.entry(session).or_default();
                apply_turn_queue_changes(entries, &changes);
                (
                    entries.is_empty(),
                    entries
                        .iter()
                        .map(|entry| (session, entry.id))
                        .collect::<HashSet<_>>(),
                )
            };
            discard_stale_shared_payloads(state);
            state
                .shared_payloads
                .retain(|key, _| key.0 != session || visible.contains(key));
            state.owned_shared.retain(|key| {
                key.0 != session
                    || visible.contains(key)
                    || state.pending_shared_payloads.contains_key(key)
            });
            if state
                .editing_shared
                .is_some_and(|edit| edit.key.0 == session && !visible.contains(&edit.key))
            {
                state.editing_shared = None;
            }
            let mut actions = Vec::new();
            if empty {
                state.shared_queues.remove(&session);
                if state.host_drain_pending.remove(&session) {
                    actions.extend(drain_local_queue(state, cx, session));
                }
            }
            if editing_conflict
                && state
                    .editing_shared
                    .is_some_and(|edit| edit.key.0 == session)
            {
                if let Some(edit) = &mut state.editing_shared {
                    edit.conflicted = true;
                }
                actions.push(shared_edit_conflict_action());
            }
            return actions;
        }
        Msg::TurnQueueCancelled { session, entries } => {
            let mut prompts = Vec::new();
            for entry in &entries {
                let payload = state
                    .pending_shared_payloads
                    .remove(&(session, entry.id))
                    .or_else(|| state.shared_payloads.remove(&(session, entry.id)));
                if let Some(payload) = payload {
                    prompts.push(payload.into_prompt(entry.text.to_string()));
                } else if entry.kind == TurnQueueKind::Prompt {
                    prompts.push(Prompt {
                        text: entry.text.to_string(),
                        attachments: Vec::new(),
                        expand_shortcuts: false,
                    });
                }
                state.owned_shared.remove(&(session, entry.id));
            }
            if !prompts.is_empty() {
                state.cancelled_shared.insert(session, prompts);
            }
            if state
                .editing_shared
                .is_some_and(|edit| edit.key.0 == session)
            {
                state.editing_shared = None;
            }
            state.shared_queues.remove(&session);
            state.host_drain_pending.remove(&session);
        }
        Msg::TurnEnded(session) => {
            if state
                .shared_queues
                .get(&session)
                .is_some_and(|entries| !entries.is_empty())
            {
                state.host_drain_pending.insert(session);
                return Vec::new();
            }
            return drain_local_queue(state, cx, session);
        }
        Msg::TurnCancelled(session) => {
            state.host_drain_pending.remove(&session);
            let mut cancelled = state.cancelled_shared.remove(&session).unwrap_or_default();
            if cancelled.is_empty()
                && let Some(entries) = state.shared_queues.remove(&session)
            {
                for entry in entries {
                    let payload = state
                        .pending_shared_payloads
                        .remove(&(session, entry.id))
                        .or_else(|| state.shared_payloads.remove(&(session, entry.id)));
                    state.owned_shared.remove(&(session, entry.id));
                    if let Some(payload) = payload {
                        cancelled.push(payload.into_prompt(entry.text.to_string()));
                    } else if entry.kind == TurnQueueKind::Prompt {
                        cancelled.push(Prompt {
                            text: entry.text.to_string(),
                            attachments: Vec::new(),
                            expand_shortcuts: false,
                        });
                    }
                }
            }
            let local = state.queues.remove(&session).unwrap_or_default();
            if !cancelled.is_empty() || !local.is_empty() {
                let mut queue = VecDeque::from(cancelled);
                queue.extend(local);
                let suppress_shortcuts = queue.iter().any(|prompt| !prompt.expand_shortcuts);
                let mut texts = Vec::new();
                let mut attachments = Vec::new();
                while let Some(prompt) = queue.pop_front() {
                    if !prompt.text.is_empty() {
                        texts.push(prompt.text);
                    }
                    attachments.extend(prompt.attachments);
                }
                if cx.active == Some(session) {
                    let existing = state.input.lines().join("\n");
                    if !existing.trim().is_empty() {
                        texts.push(existing);
                    }
                    state.input = TextArea::default();
                    state.input.insert_str(texts.join("\n\n"));
                    state.attachments.extend(attachments);
                    state.suppress_input_shortcuts |= suppress_shortcuts;
                    return vec![
                        Action::Focus(Focus::Composer),
                        Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: "Restored queued message(s) to editor.".into(),
                        }),
                    ];
                }
                let draft = state.drafts.entry(session).or_insert_with(|| Draft {
                    input: TextArea::default(),
                    attachments: Vec::new(),
                    history: None,
                    suppress_input_shortcuts: false,
                    editing_shared: None,
                });
                let queued = texts.join("\n\n");
                let merged = |existing: String| {
                    if existing.trim().is_empty() {
                        queued.clone()
                    } else if queued.is_empty() {
                        existing
                    } else {
                        format!("{queued}\n\n{existing}")
                    }
                };
                if let Some((_, original, original_suppress)) = &mut draft.history {
                    let current = merged(draft.input.lines().join("\n"));
                    let original_text = merged(original.lines().join("\n"));
                    draft.input = TextArea::default();
                    draft.input.insert_str(current);
                    *original = TextArea::default();
                    original.insert_str(original_text);
                    *original_suppress |= suppress_shortcuts;
                } else {
                    let current = merged(draft.input.lines().join("\n"));
                    draft.input = TextArea::default();
                    draft.input.insert_str(current);
                }
                draft.attachments = attachments
                    .into_iter()
                    .chain(std::mem::take(&mut draft.attachments))
                    .collect();
                draft.suppress_input_shortcuts |= suppress_shortcuts;
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: "Restored queued message(s) to that chat's draft.".into(),
                })];
            }
        }
        Msg::Key(key) => {
            if state.pending_stash_restore {
                return Vec::new();
            }
            if state.input.lines().join("\n").trim().is_empty() {
                state.suppress_input_shortcuts = false;
            }
            if state.modal.is_some() {
                return handle_modal_key(state, key, cx);
            }
            if key.code == KeyCode::Enter && key.modifiers == KeyModifiers::CONTROL {
                return submit_current_input(state, cx);
            }
            if let Some(selected) = state.slash {
                match key.code {
                    KeyCode::Esc => {
                        state.slash = None;
                        return Vec::new();
                    }
                    KeyCode::Up => {
                        state.slash = Some(selected.saturating_sub(1));
                        return Vec::new();
                    }
                    KeyCode::Down => {
                        let count = slash_entries(
                            slash_query(state).unwrap_or(""),
                            cx.model,
                            cx.active,
                            cx.commands,
                            cx.keymap,
                        )
                        .len();
                        state.slash = Some((selected + 1).min(count.saturating_sub(1)));
                        return Vec::new();
                    }
                    KeyCode::Tab if key.modifiers.is_empty() => {
                        let entries = slash_entries(
                            slash_query(state).unwrap_or(""),
                            cx.model,
                            cx.active,
                            cx.commands,
                            cx.keymap,
                        );
                        if let Some(entry) =
                            entries.get(selected.min(entries.len().saturating_sub(1)))
                        {
                            let mut completed = format!("/{}", entry.name);
                            if entry.command.id == "settings.open"
                                && let Some(page) = entry.command.arg.as_deref()
                            {
                                completed.push(' ');
                                completed.push_str(page);
                            }
                            completed.push(' ');
                            reset_input(state);
                            state.input.insert_str(completed);
                        }
                        return Vec::new();
                    }
                    KeyCode::Enter if key.modifiers.is_empty() => {
                        let entries = slash_entries(
                            slash_query(state).unwrap_or(""),
                            cx.model,
                            cx.active,
                            cx.commands,
                            cx.keymap,
                        );
                        if !entries.is_empty() {
                            return choose_slash(state, entries, selected);
                        }
                    }
                    _ => {}
                }
            }
            if matches!(key.code, KeyCode::Tab | KeyCode::Right)
                && key.modifiers.is_empty()
                && accept_prompt_suggestion(state, cx)
            {
                return Vec::new();
            }
            if matches!(key.code, KeyCode::Esc)
                && is_empty(state)
                && dismiss_prompt_suggestion(state, cx)
            {
                return Vec::new();
            }
            if state.vim_enabled && state.vim_mode == VimMode::Normal && state.slash.is_none() {
                return handle_vim_normal(state, key, cx);
            }
            let running = cx.active.is_some_and(|s| cx.model.turn_running(s));
            if !(key.code == KeyCode::Char('y')
                && key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT))
            {
                state.last_yank = None;
            }
            match key.code {
                KeyCode::Esc if state.vim_enabled && state.vim_mode == VimMode::Insert => {
                    state.vim_mode = VimMode::Normal;
                    state.vim_pending = None;
                    return Vec::new();
                }
                KeyCode::Esc if is_empty(state) => {
                    let now = cx.model.now;
                    if let Some(prev) = state.last_esc
                        && now - prev <= Duration::milliseconds(600)
                    {
                        state.last_esc = None;
                        return vec![Action::Command(Command::new("session.rewind"))];
                    }
                    state.last_esc = Some(now);
                    return Vec::new();
                }
                KeyCode::Tab if key.modifiers.is_empty() && running && !is_empty(state) => {
                    let input = state.input.lines().join("\n");
                    let remembered = record_prompt(state, cx, &input);
                    let mut actions = enqueue_with_shortcuts(
                        state,
                        cx,
                        input.trim().to_owned(),
                        !state.suppress_input_shortcuts,
                    );
                    actions.extend(remembered);
                    return actions;
                }
                KeyCode::Enter
                    if key
                        .modifiers
                        .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
                {
                    state.input.insert_newline();
                }
                KeyCode::Char('j') if key.modifiers == KeyModifiers::CONTROL => {
                    state.input.insert_newline();
                }
                KeyCode::Enter if key.modifiers == KeyModifiers::CONTROL => {
                    return submit_current_input_and_next(state, cx);
                }
                KeyCode::Enter if key.modifiers.is_empty() => {
                    return submit_current_input(state, cx);
                }
                KeyCode::Enter => {}
                KeyCode::Up if key.modifiers == KeyModifiers::ALT => {
                    return vec![Action::Command(crate::commands::Command::new(
                        "composer.popQueued",
                    ))];
                }
                KeyCode::Left
                    if key.modifiers == KeyModifiers::SHIFT
                        && is_empty(state)
                        && cx.active.is_some_and(|s| queued(state, s) > 0) =>
                {
                    return vec![Action::Command(crate::commands::Command::new(
                        "composer.popQueued",
                    ))];
                }
                KeyCode::Up if key.modifiers.is_empty() && state.input.cursor().0 == 0 => {
                    history(state, cx, true);
                }
                KeyCode::Down
                    if key.modifiers.is_empty()
                        && state.input.cursor().0 + 1 == state.input.lines().len() =>
                {
                    history(state, cx, false);
                }
                KeyCode::Left
                    if key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    state.input.move_cursor(CursorMove::WordBack);
                }
                KeyCode::Right
                    if key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    state.input.move_cursor(CursorMove::WordForward);
                }
                KeyCode::Char('b') if key.modifiers == KeyModifiers::ALT => {
                    state.input.move_cursor(CursorMove::WordBack);
                }
                KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                    let cursor = state.input.cursor();
                    let killed: String = state.input.lines()[cursor.0]
                        .chars()
                        .take(cursor.1)
                        .collect();
                    state.input.delete_line_by_head();
                    push_kill(state, killed);
                }
                KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL => {
                    let cursor = state.input.cursor();
                    let killed: String = state.input.lines()[cursor.0]
                        .chars()
                        .skip(cursor.1)
                        .collect();
                    state.input.delete_line_by_end();
                    push_kill(state, killed);
                }
                KeyCode::Char('w') if key.modifiers == KeyModifiers::CONTROL => {
                    let before = state.input.lines().join("\n");
                    state.input.delete_word();
                    let after = state.input.lines().join("\n");
                    if let Some(killed) = deleted_slice(&before, &after) {
                        push_kill(state, killed);
                    }
                }
                KeyCode::Backspace if key.modifiers == KeyModifiers::ALT => {
                    let before = state.input.lines().join("\n");
                    state.input.delete_word();
                    let after = state.input.lines().join("\n");
                    if let Some(killed) = deleted_slice(&before, &after) {
                        push_kill(state, killed);
                    }
                }
                KeyCode::Char('d') | KeyCode::Delete if key.modifiers == KeyModifiers::ALT => {
                    let before = state.input.lines().join("\n");
                    state.input.delete_next_word();
                    let after = state.input.lines().join("\n");
                    if let Some(killed) = deleted_slice(&before, &after) {
                        push_kill(state, killed);
                    }
                }
                KeyCode::Char('y') if key.modifiers == KeyModifiers::CONTROL => {
                    yank(state);
                }
                KeyCode::Char('y') if key.modifiers == KeyModifiers::ALT => {
                    yank_pop(state);
                }
                KeyCode::Char('_' | '-' | 'z') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    state.input.undo();
                }
                KeyCode::Backspace if state.input.is_empty() => {
                    state.attachments.pop();
                }
                KeyCode::Char(c)
                    if !key.modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                    ) && !c.is_control() =>
                {
                    if c == '?' && is_empty(state) {
                        return vec![Action::Command(Command::new("help.open"))];
                    }
                    if c == '/' && is_empty(state) {
                        state.slash = Some(0);
                    }
                    let cursor = state.input.cursor();
                    let mention = c == '@'
                        && state.slash.is_none()
                        && cursor.1.checked_sub(1).is_none_or(|prev| {
                            state.input.lines()[cursor.0]
                                .chars()
                                .nth(prev)
                                .is_some_and(char::is_whitespace)
                        });
                    state.input.insert_char(c);
                    if mention {
                        return vec![Action::Command(Command::new("composer.mention"))];
                    }
                }
                _ => {
                    state.input.input(key);
                }
            }
            if state.slash.is_some() {
                state.slash = slash_query(state).map(|_| 0);
            }
        }
    }
    Vec::new()
}

fn submit_current_input(state: &mut State, cx: &UpdateCx) -> Vec<Action> {
    let input = state.input.lines().join("\n");
    let remembered = record_prompt(state, cx, &input);
    let mut actions = submit_input(state, cx, &input);
    actions.extend(remembered);
    actions
}

fn submit_shared_edit(state: &mut State, cx: &UpdateCx, input: &str) -> Option<Vec<Action>> {
    let key = state.editing_shared?.key;
    let (owner, id) = key;
    let current_entry = state
        .shared_queues
        .get(&owner)
        .and_then(|entries| entries.iter().find(|entry| entry.id == id))
        .cloned();
    if cx.active != Some(owner) || current_entry.is_none() {
        state.editing_shared = None;
        return None;
    }
    let current_entry = current_entry.expect("editing entry existence was checked");
    let notice = |text: &str| {
        Some(vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: text.into(),
        })])
    };
    let mut text = input.trim().to_owned();
    if text.is_empty() {
        return notice("Edited queued prompts cannot be empty; Ctrl+C cancels the edit.");
    }
    discard_stale_shared_payload(state, key, current_entry.attachment_revision);
    let attachment_change = {
        let original = state
            .shared_payloads
            .get(&key)
            .or_else(|| state.pending_shared_payloads.get(&key));
        queued_attachment_change(original, current_entry.attachment_count, &state.attachments)
    };
    if !state.suppress_input_shortcuts && state.attachments.is_empty() {
        if text.starts_with('!') {
            return notice(
                "Shell follow-ups cannot join the shared queue; remove and requeue this prompt instead.",
            );
        }
        if let Some(expanded) = expand_project_prompt(&text, cx, owner) {
            text = expanded;
        } else if resolve_slash_command(&text, cx, Some(owner), Some(owner)).is_some() {
            return notice(
                "Slash-command follow-ups cannot join the shared queue; remove and requeue this prompt instead.",
            );
        }
    }
    if matches!(attachment_change, QueuedAttachmentChange::Unsupported) {
        return notice(
            "Attachments changed elsewhere; this client cannot safely edit them in place.",
        );
    }
    let text_changed = text != *current_entry.text;
    if !text_changed && matches!(attachment_change, QueuedAttachmentChange::Unchanged) {
        state.editing_shared = None;
        reset_input(state);
        state.attachments.clear();
        return notice("No changes to the queued prompt.");
    }
    let attachments_changed = matches!(attachment_change, QueuedAttachmentChange::Splice { .. });
    let next_revision = current_entry.attachment_revision.wrapping_add(1);
    if let Some(entries) = state.shared_queues.get_mut(&owner)
        && let Some(entry) = entries.iter_mut().find(|entry| entry.id == id)
    {
        entry.text = text.as_str().into();
        match &attachment_change {
            QueuedAttachmentChange::Unchanged | QueuedAttachmentChange::Unsupported => {}
            QueuedAttachmentChange::Splice { remove, insert, .. } => {
                entry.attachment_count = entry.attachment_count + insert.len() - remove;
                entry.attachment_revision = next_revision;
            }
        }
    }
    let full_attachments = match &attachment_change {
        QueuedAttachmentChange::Splice {
            full: Some(attachments),
            ..
        } => Some(attachments.clone()),
        _ => None,
    };
    if attachments_changed {
        let payload = if state.shared_payloads.contains_key(&key) {
            state.shared_payloads.get_mut(&key)
        } else {
            state.pending_shared_payloads.get_mut(&key)
        };
        if let Some(payload) = payload {
            payload.attachment_revision = next_revision;
            if let Some(attachments) = full_attachments.clone() {
                payload.attachments = attachments;
            }
        } else if let Some(attachments) = full_attachments {
            state.shared_payloads.insert(
                key,
                SharedPromptPayload {
                    attachments,
                    attachment_revision: next_revision,
                    expand_shortcuts: true,
                },
            );
        }
    }
    state.editing_shared = None;
    reset_input(state);
    state.attachments.clear();

    let splice = match attachment_change {
        QueuedAttachmentChange::Splice {
            start,
            remove,
            insert,
            ..
        } => Some((start, remove, insert)),
        QueuedAttachmentChange::Unchanged | QueuedAttachmentChange::Unsupported => None,
    };
    let mut commands = Vec::new();
    if let Some((start, remove, insert)) = splice {
        commands.push(EngineCommand::SpliceQueuedPromptAttachments {
            session: owner,
            id,
            text: text_changed.then_some(text),
            start,
            remove,
            insert,
        });
    } else if text_changed {
        commands.push(EngineCommand::EditQueuedPrompt {
            session: owner,
            id,
            text,
            attachments: None,
        });
    }
    Some(
        commands
            .into_iter()
            .map(|command| Action::Effect(Effect::Engine(command)))
            .collect(),
    )
}

fn submit_input(state: &mut State, cx: &UpdateCx, input: &str) -> Vec<Action> {
    if let Some(actions) = submit_shared_edit(state, cx, input) {
        return actions;
    }
    let text = input.trim();
    if !state.suppress_input_shortcuts
        && state.attachments.is_empty()
        && let Some(rest) = text.strip_prefix('!')
    {
        let (local_only, command) = match rest.strip_prefix('!') {
            Some(cmd) => (true, cmd.trim().to_owned()),
            None => (false, rest.trim().to_owned()),
        };
        reset_input(state);
        if command.is_empty() {
            return Vec::new();
        }
        let Some(session) = cx.active_session() else {
            return vec![Action::Notify(Notice {
                level: NoticeLevel::Info,
                text: "Open a session before running a shell command.".into(),
            })];
        };
        return vec![Action::Effect(Effect::RunShellCommand {
            session: session.id,
            cwd: session.cwd.clone(),
            command,
            local_only,
        })];
    }
    if let Some(command) = executable_slash_command(state, cx, text) {
        if command.id == "session.bugCatcher" && cx.active.is_none() {
            return vec![Action::Notify(Notice {
                level: NoticeLevel::Info,
                text: "Open or start a chat before running /bug-catcher.".into(),
            })];
        }
        reset_input(state);
        return vec![Action::Command(command)];
    }
    send_with_shortcuts(state, cx, text.to_owned(), !state.suppress_input_shortcuts)
}

fn resolve_slash_command(
    text: &str,
    cx: &UpdateCx,
    context: Option<SessionId>,
    target: Option<SessionId>,
) -> Option<Command> {
    let rest = text.strip_prefix('/')?;
    let (name, tail) = rest.split_at(rest.find(char::is_whitespace).unwrap_or(rest.len()));
    let arg = Some(tail.trim()).filter(|s| !s.is_empty());
    let mut entry = SLASH_NAMES
        .iter()
        .chain(SLASH_ALIASES)
        .find(|(builtin, _)| name.eq_ignore_ascii_case(builtin))
        .and_then(|&(builtin, id)| builtin_slash_entry(builtin, id, cx.commands, cx.keymap))
        .or_else(|| {
            slash_entries(name, cx.model, context, cx.commands, cx.keymap)
                .into_iter()
                .find(|entry| entry.name.eq_ignore_ascii_case(name))
        })?;
    if let Some(arg) = arg {
        if entry.command.id == "composer.slash" {
            entry.command.arg = Some(format!("{} {arg}", entry.name));
        } else if entry.command.id == "composer.saveTemplate" {
            entry.command.arg = Some(tail.trim_start_matches([' ', '\t']).trim_end().to_owned());
        } else if entry.command.arg.is_none() {
            entry.command.arg = Some(arg.to_owned());
        }
    }
    entry.command.target = target;
    Some(entry.command)
}

fn template_key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn find_template(templates: &[Template], name: &str) -> Option<usize> {
    let key = template_key(name);
    if key.is_empty() {
        return None;
    }
    templates
        .iter()
        .position(|template| template_key(&template.name) == key)
}

fn save_template(state: &mut State, name: &str, text: String) -> Vec<Action> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let notice = match find_template(&state.templates, &name) {
        Some(index) => {
            state.templates[index] = Template {
                name: name.clone(),
                text,
            };
            format!("Updated template \"{name}\".")
        }
        None => {
            state.templates.push(Template {
                name: name.clone(),
                text,
            });
            format!("Saved template \"{name}\". Insert it with /template {name}.")
        }
    };
    vec![
        Action::Effect(Effect::SavePrefs),
        Action::Notify(Notice {
            level: NoticeLevel::Success,
            text: notice,
        }),
    ]
}

fn insert_template(state: &mut State, index: usize, background: Option<SessionId>) -> Vec<Action> {
    let text = state.templates[index]
        .text
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if let Some(session) = background {
        let draft = state.drafts.entry(session).or_insert_with(|| Draft {
            input: TextArea::default(),
            attachments: Vec::new(),
            history: None,
            suppress_input_shortcuts: false,
            editing_shared: None,
        });
        draft.input.insert_str(text);
        return Vec::new();
    }
    state.slash = None;
    state.history = None;
    state.input.insert_str(text);
    vec![Action::Focus(Focus::Composer)]
}

fn delete_template(state: &mut State, index: usize) -> Vec<Action> {
    let template = state.templates.remove(index);
    vec![
        Action::Effect(Effect::SavePrefs),
        Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: format!("Deleted template \"{}\".", template.name),
        }),
    ]
}

fn preset_starts_turn(state: &State, cx: &UpdateCx, command: &Command) -> bool {
    let Some(slot) = command
        .arg
        .as_deref()
        .and_then(|arg| arg.trim().parse::<usize>().ok())
        .filter(|slot| *slot >= 1)
    else {
        return false;
    };
    let Some(prompt) = state
        .presets
        .get(slot - 1)
        .and_then(|preset| preset.prompt.as_deref())
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
    else {
        return false;
    };
    let target = command.target.or(cx.active);
    if let Some(rest) = prompt.strip_prefix('!') {
        let shell = match rest.strip_prefix('!') {
            Some(command) => command.trim(),
            None => rest.trim(),
        };
        if !shell.is_empty() && target.is_some_and(|session| cx.model.session(session).is_some()) {
            return false;
        }
    }
    if let Some(resolved) = resolve_slash_command(prompt, cx, target, target) {
        return command_starts_turn(&resolved);
    }
    true
}

fn command_starts_turn(command: &Command) -> bool {
    match command.id.as_str() {
        "composer.slash" | "composer.steer" | "composer.plan" | "composer.research"
        | "session.review" => command
            .arg
            .as_deref()
            .is_some_and(|arg| !arg.trim().is_empty()),
        "session.start" | "session.compact" | "session.recap" | "session.bugCatcher"
        | "session.init" => true,
        _ => false,
    }
}

fn starts_turn(state: &State, cx: &UpdateCx, actions: &[Action]) -> bool {
    actions.iter().any(|action| match action {
        Action::SubmitPrompt { .. }
        | Action::QueuePrompt { .. }
        | Action::SteerTurn { .. }
        | Action::StartChat { .. } => true,
        Action::Command(command) => {
            if command.id == "composer.presets" {
                preset_starts_turn(state, cx, command)
            } else {
                command_starts_turn(command)
            }
        }
        _ => false,
    })
}

fn expand_project_prompt(text: &str, cx: &UpdateCx, session: SessionId) -> Option<String> {
    let rest = text.strip_prefix('/')?;
    let (name, args) = match rest.split_once(char::is_whitespace) {
        Some((name, args)) => (name, args.trim()),
        None => (rest, ""),
    };
    if builtin_slash_name(name) {
        return None;
    }
    let project = cx
        .model
        .prompt_commands
        .get(&session)
        .into_iter()
        .flatten()
        .find(|entry| entry.name.eq_ignore_ascii_case(name))?;
    let mut text = if project.prompt.contains("$ARGUMENTS") {
        project.prompt.replace("$ARGUMENTS", args)
    } else if args.is_empty() {
        project.prompt.clone()
    } else {
        format!("{}\n\n{args}", project.prompt)
    };
    if text.ends_with('\n') {
        text.pop();
    }
    Some(text)
}

fn dispatch_prompt(
    state: &mut State,
    session: SessionId,
    mut prompt: Prompt,
    cx: &UpdateCx,
) -> Vec<Action> {
    let text = prompt.text.trim();
    if prompt.expand_shortcuts
        && !prompt.attachments.is_empty()
        && let Some(expanded) = expand_project_prompt(text, cx, session)
    {
        prompt.text = expanded;
        prompt.expand_shortcuts = false;
        return if prompt.text.trim().is_empty() {
            Vec::new()
        } else {
            vec![submit(session, prompt)]
        };
    }
    if prompt.expand_shortcuts
        && prompt.attachments.is_empty()
        && let Some(rest) = text.strip_prefix('!')
    {
        let (local_only, command) = match rest.strip_prefix('!') {
            Some(cmd) => (true, cmd.trim().to_owned()),
            None => (false, rest.trim().to_owned()),
        };
        if !command.is_empty()
            && let Some(meta) = cx.model.session(session)
        {
            return vec![Action::Effect(Effect::RunShellCommand {
                session,
                cwd: meta.cwd.clone(),
                command,
                local_only,
            })];
        }
    }
    if prompt.expand_shortcuts
        && prompt.attachments.is_empty()
        && let Some(command) = resolve_slash_command(text, cx, Some(session), Some(session))
    {
        let _ = state;
        return vec![Action::Command(command.for_session(session))];
    }
    vec![submit(session, prompt)]
}

fn deleted_slice(before: &str, after: &str) -> Option<String> {
    if before.len() <= after.len() {
        return None;
    }
    let prefix = before
        .chars()
        .zip(after.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = before
        .chars()
        .rev()
        .zip(after.chars().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let chars: Vec<char> = before.chars().collect();
    let end = chars.len().saturating_sub(suffix).max(prefix);
    (end > prefix).then(|| chars[prefix..end].iter().collect())
}

fn step_effort(cx: &UpdateCx, delta: isize, wrap: bool) -> Vec<Action> {
    let Some(session) = cx.active_session() else {
        return Vec::new();
    };
    let Some(caps) = cx.model.capabilities.get(&session.account) else {
        return Vec::new();
    };
    if caps.efforts.is_empty() {
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "Reasoning level is not configurable for this account.".into(),
        })];
    }
    let current = cx
        .model
        .configs
        .get(&session.id)
        .and_then(|cfg| cfg.effort.as_deref())
        .and_then(|cur| caps.efforts.iter().position(|e| e == cur))
        .unwrap_or(0) as isize;
    let len = caps.efforts.len() as isize;
    let next_idx = if wrap {
        (current + delta).rem_euclid(len) as usize
    } else {
        (current + delta).clamp(0, len - 1) as usize
    };
    let next = caps.efforts[next_idx].clone();
    vec![
        Action::Effect(Effect::Engine(EngineCommand::SetSessionConfig {
            session: session.id,
            setting: SessionSetting::Effort(next.clone()),
        })),
        Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: format!("Reasoning level: {next}"),
        }),
    ]
}

fn active_model_pool(state: &State, cx: &UpdateCx) -> Vec<String> {
    let Some(session) = cx.active_session() else {
        return Vec::new();
    };
    let Some(caps) = cx.model.capabilities.get(&session.account) else {
        return Vec::new();
    };
    let available: Vec<String> = caps.models.iter().map(|m| m.id.clone()).collect();
    if state.scoped_models.is_empty() {
        return available;
    }
    let scoped: Vec<String> = state
        .scoped_models
        .iter()
        .filter(|id| available.contains(id))
        .cloned()
        .collect();
    if scoped.is_empty() { available } else { scoped }
}

fn cycle_model(state: &State, cx: &UpdateCx, forward: bool) -> Vec<Action> {
    let Some(session) = cx.active_session() else {
        return Vec::new();
    };
    let pool = active_model_pool(state, cx);
    if pool.is_empty() {
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "No models available to cycle for this account.".into(),
        })];
    }
    let current = cx
        .model
        .configs
        .get(&session.id)
        .and_then(|cfg| cfg.model.as_deref())
        .and_then(|cur| pool.iter().position(|m| m == cur));
    let len = pool.len();
    let next_idx = match current {
        Some(i) if forward => (i + 1) % len,
        Some(i) => (i + len - 1) % len,
        None => 0,
    };
    let next = pool[next_idx].clone();
    vec![
        Action::Effect(Effect::Engine(EngineCommand::SetSessionConfig {
            session: session.id,
            setting: SessionSetting::Model(next.clone()),
        })),
        Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: format!("Model: {next}"),
        }),
    ]
}

fn apply_preset(
    state: &mut State,
    preset: Preset,
    cx: &UpdateCx,
    target: Option<SessionId>,
) -> Vec<Action> {
    let Some(session) = target.or(cx.active) else {
        return Vec::new();
    };
    let mut actions = Vec::new();
    if let Some(model) = preset.model {
        actions.push(Action::Effect(Effect::Engine(
            EngineCommand::SetSessionConfig {
                session,
                setting: SessionSetting::Model(model),
            },
        )));
    }
    if let Some(effort) = preset.effort {
        actions.push(Action::Effect(Effect::Engine(
            EngineCommand::SetSessionConfig {
                session,
                setting: SessionSetting::Effort(effort),
            },
        )));
    }
    if let Some(mode) = preset.mode {
        actions.push(Action::Effect(Effect::Engine(
            EngineCommand::SetSessionConfig {
                session,
                setting: SessionSetting::Mode(mode),
            },
        )));
    }
    if let Some(permission) = preset.permission {
        actions.push(Action::Effect(Effect::Engine(
            EngineCommand::SetSessionConfig {
                session,
                setting: SessionSetting::Permission(permission),
            },
        )));
    }
    if preset.fast {
        actions.push(Action::Effect(Effect::Engine(
            EngineCommand::SetSessionConfig {
                session,
                setting: SessionSetting::Fast(true),
            },
        )));
    }
    if let Some(prompt) = preset.prompt {
        let prompt = Prompt {
            text: prompt,
            attachments: Vec::new(),
            expand_shortcuts: true,
        };
        let text = prompt.text.trim();
        let name = text
            .split_once(char::is_whitespace)
            .map_or(text, |(name, _)| name);
        let immediate = name.eq_ignore_ascii_case("/steer") || name.eq_ignore_ascii_case("/stop");
        if target.is_none() && cx.model.turn_running(session) && !immediate {
            state.queues.entry(session).or_default().push_back(prompt);
        } else {
            actions.extend(dispatch_prompt(state, session, prompt, cx));
        }
    } else {
        actions.push(Action::Notify(Notice {
            level: NoticeLevel::Success,
            text: format!("Applied preset \"{}\".", preset.name),
        }));
    }
    actions
}

const STATUSLINE_ITEMS: &[(&str, &str)] = &[
    ("account", "Active account"),
    ("model", "Model name"),
    (
        "model-with-reasoning",
        "Model name with its reasoning level",
    ),
    ("effort", "Reasoning effort (intelligence)"),
    ("speed", "Speed: standard or fast"),
    ("fast", "Fast mode badge"),
    ("mode", "Interaction mode (build/plan)"),
    ("permission", "Approvals: ask, auto, full access or bypass"),
    ("context", "Context window used"),
    ("cost", "Estimated session cost"),
    ("tokens", "Tokens used in this chat"),
    ("five-hour-limit", "5-hour usage limit of this account"),
    ("weekly-limit", "Weekly usage limit of this account"),
    ("branch", "Git branch"),
    ("cwd", "Working directory"),
    ("goal", "Active task goal"),
];

const DEFAULT_STATUSLINE: &[&str] = &["model", "effort", "context", "speed"];

fn current_statusline(state: &State) -> Vec<String> {
    state
        .status_line
        .clone()
        .unwrap_or_else(|| DEFAULT_STATUSLINE.iter().map(|s| (*s).to_owned()).collect())
}

fn all_known_models(model: &Model, active: Option<SessionId>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(session) = active.and_then(|id| model.session(id))
        && let Some(caps) = model.capabilities.get(&session.account)
    {
        for m in &caps.models {
            if !out.contains(&m.id) {
                out.push(m.id.clone());
            }
        }
    }
    for caps in model.capabilities.values() {
        for m in &caps.models {
            if !out.contains(&m.id) {
                out.push(m.id.clone());
            }
        }
    }
    out
}

fn handle_modal_key(state: &mut State, key: KeyEvent, cx: &UpdateCx) -> Vec<Action> {
    let Some(modal) = state.modal else {
        return Vec::new();
    };
    match modal {
        Modal::ScopedModels { mut cursor } => {
            let models = all_known_models(cx.model, cx.active);
            let limit = models.len().saturating_sub(1);
            cursor = cursor.min(limit);
            match key.code {
                KeyCode::Esc => {
                    state.modal = None;
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
                KeyCode::Char('s') if key.modifiers == KeyModifiers::CONTROL => {
                    state.modal = None;
                    return vec![
                        Action::Effect(Effect::SavePrefs),
                        Action::Notify(Notice {
                            level: NoticeLevel::Success,
                            text: "Saved scoped models.".into(),
                        }),
                    ];
                }
                KeyCode::Up if key.modifiers == KeyModifiers::ALT => {
                    if let Some(id) = models.get(cursor)
                        && let Some(pos) = state.scoped_models.iter().position(|m| m == id)
                        && pos > 0
                    {
                        state.scoped_models.swap(pos, pos - 1);
                    }
                    state.modal = Some(Modal::ScopedModels { cursor });
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
                KeyCode::Down if key.modifiers == KeyModifiers::ALT => {
                    if let Some(id) = models.get(cursor)
                        && let Some(pos) = state.scoped_models.iter().position(|m| m == id)
                        && pos + 1 < state.scoped_models.len()
                    {
                        state.scoped_models.swap(pos, pos + 1);
                    }
                    state.modal = Some(Modal::ScopedModels { cursor });
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    state.modal = Some(Modal::ScopedModels {
                        cursor: cursor.saturating_sub(1),
                    });
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    state.modal = Some(Modal::ScopedModels {
                        cursor: (cursor + 1).min(limit),
                    });
                }
                KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
                    state.scoped_models = models;
                    state.modal = Some(Modal::ScopedModels { cursor });
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
                KeyCode::Char('x') if key.modifiers == KeyModifiers::CONTROL => {
                    state.scoped_models.clear();
                    state.modal = Some(Modal::ScopedModels { cursor });
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
                KeyCode::Char(' ') | KeyCode::Enter => {
                    if let Some(id) = models.get(cursor) {
                        if let Some(pos) = state.scoped_models.iter().position(|m| m == id) {
                            state.scoped_models.remove(pos);
                        } else {
                            state.scoped_models.push(id.clone());
                        }
                    }
                    state.modal = Some(Modal::ScopedModels { cursor });
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
                _ => {}
            }
        }
        Modal::StatusLine { mut cursor } => {
            let limit = STATUSLINE_ITEMS.len().saturating_sub(1);
            cursor = cursor.min(limit);
            match key.code {
                KeyCode::Esc => {
                    state.modal = None;
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
                KeyCode::Char('s') if key.modifiers == KeyModifiers::CONTROL => {
                    state.modal = None;
                    return vec![
                        Action::Effect(Effect::SavePrefs),
                        Action::Notify(Notice {
                            level: NoticeLevel::Success,
                            text: "Saved status line layout.".into(),
                        }),
                    ];
                }
                KeyCode::Enter => {
                    state.modal = None;
                    return vec![
                        Action::Effect(Effect::SavePrefs),
                        Action::Notify(Notice {
                            level: NoticeLevel::Success,
                            text: "Saved the command bar.".into(),
                        }),
                    ];
                }
                KeyCode::Left | KeyCode::Up
                    if key.modifiers == KeyModifiers::ALT || key.code == KeyCode::Left =>
                {
                    let mut list = current_statusline(state);
                    let id = STATUSLINE_ITEMS[cursor].0;
                    if let Some(pos) = list.iter().position(|item| item == id)
                        && pos > 0
                    {
                        list.swap(pos, pos - 1);
                        state.status_line = Some(list);
                    }
                    state.modal = Some(Modal::StatusLine { cursor });
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
                KeyCode::Right | KeyCode::Down
                    if key.modifiers == KeyModifiers::ALT || key.code == KeyCode::Right =>
                {
                    let mut list = current_statusline(state);
                    let id = STATUSLINE_ITEMS[cursor].0;
                    if let Some(pos) = list.iter().position(|item| item == id)
                        && pos + 1 < list.len()
                    {
                        list.swap(pos, pos + 1);
                        state.status_line = Some(list);
                    }
                    state.modal = Some(Modal::StatusLine { cursor });
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    state.modal = Some(Modal::StatusLine {
                        cursor: cursor.saturating_sub(1),
                    });
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    state.modal = Some(Modal::StatusLine {
                        cursor: (cursor + 1).min(limit),
                    });
                }
                KeyCode::Char('r') => {
                    state.status_line = None;
                    state.modal = Some(Modal::StatusLine { cursor });
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
                KeyCode::Char(' ') => {
                    let mut list = current_statusline(state);
                    let id = STATUSLINE_ITEMS[cursor].0;
                    if let Some(pos) = list.iter().position(|item| item == id) {
                        list.remove(pos);
                    } else {
                        list.push(id.to_owned());
                    }
                    state.status_line = Some(list);
                    state.modal = Some(Modal::StatusLine { cursor });
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
                _ => {}
            }
        }
        Modal::Presets { mut cursor } => {
            let limit = state.presets.len().saturating_sub(1);
            cursor = cursor.min(limit);
            match key.code {
                KeyCode::Esc => {
                    state.modal = None;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    state.modal = Some(Modal::Presets {
                        cursor: cursor.saturating_sub(1),
                    });
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    state.modal = Some(Modal::Presets {
                        cursor: (cursor + 1).min(limit),
                    });
                }
                KeyCode::Char(c @ '1'..='9') => {
                    let idx = (c as u8 - b'1') as usize;
                    if let Some(preset) = state.presets.get(idx).cloned() {
                        state.modal = None;
                        return apply_preset(state, preset, cx, None);
                    }
                }
                KeyCode::Enter => {
                    if let Some(preset) = state.presets.get(cursor).cloned() {
                        state.modal = None;
                        return apply_preset(state, preset, cx, None);
                    }
                }
                KeyCode::Char('s') => {
                    if let Some(session) = cx.active
                        && let Some(cfg) = cx.model.configs.get(&session)
                    {
                        let model = cfg.model.clone().unwrap_or_else(|| "default".into());
                        let effort = cfg.effort.clone().unwrap_or_else(|| "default".into());
                        let name = format!("{model} · {effort}");
                        state.presets.push(Preset {
                            name,
                            prompt: None,
                            model: cfg.model.clone(),
                            effort: cfg.effort.clone(),
                            mode: cfg.mode.clone(),
                            permission: cfg.permission.clone(),
                            fast: cfg.fast,
                        });
                        state.modal = Some(Modal::Presets {
                            cursor: state.presets.len().saturating_sub(1),
                        });
                        return vec![
                            Action::Effect(Effect::SavePrefs),
                            Action::Notify(Notice {
                                level: NoticeLevel::Success,
                                text: "Saved current session configuration as a preset.".into(),
                            }),
                        ];
                    }
                }
                KeyCode::Char('n') => {
                    let initial = state.input.lines().join("\n").trim().to_owned();
                    state.modal = None;
                    return vec![Action::OpenPicker(Spec {
                        title: "Save prompt or slash command preset".into(),
                        kind: Kind::Input { initial },
                        purpose: Purpose::Module {
                            owner: "composer",
                            tag: "preset_prompt".into(),
                        },
                    })];
                }
                KeyCode::Char('d') | KeyCode::Delete if cursor < state.presets.len() => {
                    state.presets.remove(cursor);
                    state.modal = Some(Modal::Presets {
                        cursor: cursor.min(state.presets.len().saturating_sub(1)),
                    });
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
                _ => {}
            }
        }
    }
    Vec::new()
}

fn handle_vim_normal(state: &mut State, key: KeyEvent, cx: &UpdateCx) -> Vec<Action> {
    if let Some(pending) = state.vim_pending.take() {
        match (pending, key.code) {
            ('d', KeyCode::Char('d')) => {
                state.input.move_cursor(CursorMove::Head);
                state.input.delete_line_by_end();
                state.input.delete_next_char();
            }
            ('c', KeyCode::Char('c')) => {
                state.input.move_cursor(CursorMove::Head);
                state.input.delete_line_by_end();
                state.vim_mode = VimMode::Insert;
            }
            ('g', KeyCode::Char('g')) => {
                state.input.move_cursor(CursorMove::Top);
            }
            _ => {}
        }
        return Vec::new();
    }
    match key.code {
        KeyCode::Char('i') => state.vim_mode = VimMode::Insert,
        KeyCode::Char('I') => {
            state.input.move_cursor(CursorMove::Head);
            state.vim_mode = VimMode::Insert;
        }
        KeyCode::Char('a') => {
            state.input.move_cursor(CursorMove::Forward);
            state.vim_mode = VimMode::Insert;
        }
        KeyCode::Char('A') => {
            state.input.move_cursor(CursorMove::End);
            state.vim_mode = VimMode::Insert;
        }
        KeyCode::Char('o') => {
            state.input.move_cursor(CursorMove::End);
            state.input.insert_newline();
            state.vim_mode = VimMode::Insert;
        }
        KeyCode::Char('O') => {
            state.input.move_cursor(CursorMove::Head);
            state.input.insert_newline();
            state.input.move_cursor(CursorMove::Up);
            state.vim_mode = VimMode::Insert;
        }
        KeyCode::Char('h') | KeyCode::Left => state.input.move_cursor(CursorMove::Back),
        KeyCode::Char('l') | KeyCode::Right => state.input.move_cursor(CursorMove::Forward),
        KeyCode::Char('j') | KeyCode::Down => state.input.move_cursor(CursorMove::Down),
        KeyCode::Char('k') | KeyCode::Up => state.input.move_cursor(CursorMove::Up),
        KeyCode::Char('w') => state.input.move_cursor(CursorMove::WordForward),
        KeyCode::Char('b') => state.input.move_cursor(CursorMove::WordBack),
        KeyCode::Char('e') => state.input.move_cursor(CursorMove::WordEnd),
        KeyCode::Char('0') | KeyCode::Char('^') => state.input.move_cursor(CursorMove::Head),
        KeyCode::Char('$') => state.input.move_cursor(CursorMove::End),
        KeyCode::Char('G') => state.input.move_cursor(CursorMove::Bottom),
        KeyCode::Char('x') => {
            state.input.delete_next_char();
        }
        KeyCode::Char('D') => {
            state.input.delete_line_by_end();
        }
        KeyCode::Char('C') => {
            state.input.delete_line_by_end();
            state.vim_mode = VimMode::Insert;
        }
        KeyCode::Char('u') => {
            state.input.undo();
        }
        KeyCode::Char('p') => {
            return vec![Action::Effect(Effect::ReadClipboard)];
        }
        KeyCode::Char(c @ ('d' | 'c' | 'g')) => {
            state.vim_pending = Some(c);
        }
        KeyCode::Char('?') if is_empty(state) => {
            return vec![Action::Command(Command::new("help.open"))];
        }
        KeyCode::Char('/') if is_empty(state) => {
            state.vim_mode = VimMode::Insert;
            state.input.insert_char('/');
            state.slash = Some(0);
        }
        KeyCode::Enter if key.modifiers.is_empty() => {
            return submit_current_input(state, cx);
        }
        KeyCode::Esc if is_empty(state) => {
            let now = cx.model.now;
            if let Some(prev) = state.last_esc
                && now - prev <= Duration::milliseconds(600)
            {
                state.last_esc = None;
                return vec![Action::Command(Command::new("session.rewind"))];
            }
            state.last_esc = Some(now);
        }
        _ => {}
    }
    Vec::new()
}

fn prompt_suggestion_width(composer_width: u16) -> usize {
    usize::from(composer_width.saturating_sub(4).max(1))
}

fn visible_prompt_suggestion<'a>(
    state: &State,
    model: &'a Model,
    active: Option<SessionId>,
    width: usize,
    height: usize,
) -> Option<&'a str> {
    if !is_empty(state) {
        return None;
    }
    let session = active?;
    let suggestion = model.prompt_suggestions.get(&session)?;
    if state
        .dismissed_suggestions
        .get(&session)
        .is_some_and(|dismissed| dismissed == suggestion)
    {
        return None;
    }
    (wrap_prompt_suggestion(suggestion, width).len() <= height.min(usize::from(MAX_COMPOSER_LINES)))
        .then_some(suggestion)
}

fn wrap_prompt_suggestion(suggestion: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut cursor_row = true;
    for logical in suggestion.lines() {
        let mut row = String::new();
        let mut row_width = 0usize;
        let mut available = if cursor_row {
            width.saturating_sub(1).max(1)
        } else {
            width
        };
        for grapheme in logical.graphemes(true) {
            let grapheme_width = if grapheme == "\t" {
                8 - row_width % 8
            } else if grapheme.contains(char::is_control) {
                0
            } else {
                UnicodeWidthStr::width(grapheme)
            };
            if !row.is_empty() && row_width + grapheme_width > available {
                rows.push(std::mem::take(&mut row));
                row_width = 0;
                available = width;
            }
            row.push_str(grapheme);
            row_width += grapheme_width;
        }
        rows.push(row);
        cursor_row = false;
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

pub(crate) fn prompt_suggestion_visible(
    state: &State,
    model: &Model,
    active: Option<SessionId>,
    layout: &Layout,
) -> bool {
    visible_prompt_suggestion(
        state,
        model,
        active,
        prompt_suggestion_width(layout.composer.width),
        usize::from(layout.input.height),
    )
    .is_some()
}

fn styled_prompt_suggestion(suggestion: &str, width: usize, hint_style: Style) -> Text<'static> {
    const HINT: &str = " · Tab";
    Text::from(
        wrap_prompt_suggestion(suggestion, width)
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                if index == 0 && row.width() + HINT.width() <= width.saturating_sub(1) {
                    Line::from(vec![Span::raw(row), Span::styled(HINT, hint_style)])
                } else {
                    Line::raw(row)
                }
            })
            .collect::<Vec<_>>(),
    )
}

fn placeholder(model: &Model, active: Option<SessionId>, width: u16) -> String {
    let Some(session) = active.and_then(|id| model.session(id)) else {
        return "Type to start a new chat".into();
    };
    let name = model
        .account(session.account)
        .map_or_else(|| "the agent".into(), |account| account.display_name());
    let full = format!("Ask {name} anything");
    if full.width() <= usize::from(width) {
        full
    } else {
        format!("Ask {name}")
    }
}

pub fn view(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let focused = cx.focus == Focus::Composer;
    let shell_mode = is_shell_input(state);
    let borders = if area.height >= 3 {
        Borders::ALL
    } else {
        Borders::TOP
    };
    let border_role = if shell_mode {
        Role::Warning
    } else if focused {
        Role::BorderFocus
    } else {
        Role::Border
    };
    let block = Block::new()
        .borders(borders)
        .border_type(BorderType::Rounded)
        .border_style(cx.theme.fg(border_role))
        .style(cx.theme.pair(Role::Text, Role::ComposerBg));
    let inner = block.inner(area);
    block.render(area, buf);
    if inner.is_empty() {
        return;
    }
    if cx.layout.composer_framed {
        let editor = cx.layout.input.intersection(inner);
        if !state.attachments.is_empty() && editor.bottom() < inner.bottom() {
            let count = state.attachments.len();
            buf.set_stringn(
                editor.x,
                editor.bottom(),
                format!("[{count} attached]"),
                usize::from(editor.width),
                cx.theme.fg(Role::Accent),
            );
        }
        render_input(state, cx, editor, buf);
        view_bar(state, cx, cx.layout.controls.intersection(inner), buf);
        return;
    }
    buf.set_stringn(
        inner.x,
        inner.y,
        if shell_mode { "!" } else { "›" },
        1,
        cx.theme.fg(if shell_mode {
            Role::Warning
        } else if focused {
            Role::Accent
        } else {
            Role::TextMuted
        }),
    );
    if inner.width <= 2 {
        return;
    }
    let mut editor = Rect::new(inner.x + 2, inner.y, inner.width - 2, inner.height);
    if !state.attachments.is_empty() && editor.height > 1 {
        editor.height -= 1;
        let count = state.attachments.len();
        buf.set_stringn(
            editor.x,
            editor.bottom(),
            format!("[{count} attached]"),
            usize::from(editor.width),
            cx.theme.fg(Role::TextMuted),
        );
    }
    render_input(state, cx, editor, buf);
}

fn render_input(state: &State, cx: &ViewCx, editor: Rect, buf: &mut Buffer) {
    if editor.is_empty() {
        return;
    }
    let focused = cx.focus == Focus::Composer;
    let mut cache = state.render_input_cache.borrow_mut();
    if cache.as_ref().is_none_or(|cached| {
        cached.revision != state.input_revision
            || cached.width != editor.width
            || cached.height != editor.height
    }) {
        let mut input = state.input.clone();
        input.set_wrap_mode(WrapMode::Glyph);
        *cache = Some(InputRenderCache {
            revision: state.input_revision,
            width: editor.width,
            height: editor.height,
            input,
            frame: None,
        });
    }
    let cache = cache.as_mut().expect("input cache initialized");
    let input = &mut cache.input;
    input.set_style(cx.theme.pair(Role::Text, Role::ComposerBg));
    input.set_cursor_style(if focused {
        cx.theme.pair(Role::Bg, Role::Text)
    } else {
        input.style()
    });
    input.set_cursor_line_style(input.style());
    input.set_selection_style(cx.theme.pair(Role::SelectionFg, Role::SelectionBg));
    if state.attachments.is_empty() {
        if let Some(suggestion) = visible_prompt_suggestion(
            state,
            cx.model,
            cx.active,
            prompt_suggestion_width(cx.layout.composer.width),
            usize::from(editor.height),
        ) {
            input.set_styled_placeholder(styled_prompt_suggestion(
                suggestion,
                prompt_suggestion_width(cx.layout.composer.width),
                cx.theme.fg(Role::TextFaint),
            ));
        } else {
            input.set_placeholder_text(placeholder(cx.model, cx.active, editor.width));
        }
        input.set_placeholder_style(cx.theme.fg(Role::ComposerPlaceholder));
    } else {
        input.set_placeholder_text("");
    }
    let key = RenderKey {
        style: input.style(),
        cursor: input.cursor_style(),
        cursor_line: input.cursor_line_style(),
        selection: input.selection_style(),
    };
    let cacheable = !input.is_empty() && editor.intersection(buf.area) == editor;
    if cacheable
        && let Some(frame) = &cache.frame
        && frame.key == key
        && region_cells(buf, editor).eq(frame.before.chunks(usize::from(editor.width)))
    {
        for (row, cells) in region_rows(editor).zip(frame.after.chunks(usize::from(editor.width))) {
            let start = buf.index_of(editor.x, row);
            buf.content[start..start + cells.len()].clone_from_slice(cells);
        }
        return;
    }
    let before = cacheable.then(|| region_cells(buf, editor).flatten().cloned().collect());
    (&*input).render(editor, buf);
    cache.frame = before.map(|before| RenderedInput {
        key,
        before,
        after: region_cells(buf, editor).flatten().cloned().collect(),
    });
}

fn region_rows(area: Rect) -> std::ops::Range<u16> {
    area.top()..area.bottom()
}

fn region_cells(buf: &Buffer, area: Rect) -> impl Iterator<Item = &[Cell]> {
    region_rows(area).map(move |row| {
        let start = buf.index_of(area.x, row);
        &buf.content[start..start + usize::from(area.width)]
    })
}

const NEWLINE_HINT: &str = "Alt+Enter new line";
const HINT: &str = "hint";
const STATUS: &str = "status";
const SEPARATOR: &str = " · ";

fn view_bar(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    if area.is_empty() {
        return;
    }
    let theme = cx.theme;
    let chips = bar(
        state,
        cx.model,
        cx.active,
        cx.focus,
        area,
        cx.usage_show_remaining,
    );
    for pair in chips.windows(2) {
        if pair[0].left && pair[1].left {
            buf.set_stringn(
                pair[0].x + pair[0].width,
                area.y,
                SEPARATOR,
                SEPARATOR.width(),
                theme.fg(Role::TextFaint),
            );
        }
    }
    for chip in chips {
        let role = match chip.command {
            "composer.account" | "composer.model" => Role::FooterText,
            STATUS | "composer.queueInspect" => Role::Accent,
            HINT | "inspector.context" => Role::TextFaint,
            _ => Role::TextMuted,
        };
        buf.set_stringn(
            chip.x,
            area.y,
            &chip.label,
            usize::from(chip.width),
            theme.fg(role),
        );
    }
}

pub fn view_footer(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    buf.set_style(area, cx.theme.pair(Role::FooterText, Role::Bg));
    view_bar(state, cx, area, buf);
}

fn bar_status(state: &State, model: &Model, active: Option<SessionId>, focus: Focus) -> String {
    let mode = if focus != Focus::Composer {
        ""
    } else if state.vim_enabled {
        match state.vim_mode {
            VimMode::Normal => "NORMAL",
            VimMode::Insert => "INSERT",
        }
    } else if is_local_shell_input(state) {
        "LOCAL!"
    } else if is_shell_input(state) {
        "SHELL!"
    } else {
        ""
    };
    let status = footer_turn_status(state, model, active);
    [mode, status]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

fn footer_turn_status(state: &State, model: &Model, active: Option<SessionId>) -> &'static str {
    let Some(session) = active else {
        return "";
    };
    let running = if state.vim_enabled && state.vim_mode == VimMode::Insert {
        "Running"
    } else {
        "Running · Esc stop"
    };
    match model.status_of(session) {
        SessionStatus::Running => running,
        SessionStatus::WaitingPermission => "Permission needed",
        _ => "",
    }
}

fn footer_queue_status(state: &State, active: Option<SessionId>) -> String {
    let Some(session) = active else {
        return String::new();
    };
    let count = queued(state, session);
    let shared = state.shared_queues.get(&session).map_or(0, Vec::len);
    let status = match (count, shared) {
        (0, _) => String::new(),
        (count, shared) if shared == count => format!("{count} queued · shared"),
        (count, 0) => format!("{count} queued · this client"),
        (count, shared) => format!("{count} queued · {shared} shared"),
    };
    if !status.is_empty()
        && let Some(edit) = state.editing_shared.filter(|edit| edit.key.0 == session)
    {
        if edit.conflicted {
            format!("editing conflict · {status}")
        } else {
            format!("editing queue · {status}")
        }
    } else {
        status
    }
}

struct Chip {
    command: &'static str,
    label: String,
    left: bool,
    x: u16,
    width: u16,
}

impl Chip {
    fn clickable(&self) -> bool {
        self.command != HINT && self.command != STATUS
    }
}

const CHIP_DROP_ORDER: [&str; 14] = [
    "usage.open",
    "session.goal",
    "session.pwd",
    "git.branch",
    "inspector.context",
    "composer.mode",
    "composer.permission",
    "composer.account",
    HINT,
    "composer.fast",
    "composer.effort",
    "composer.queueInspect",
    STATUS,
    "composer.model",
];

fn bar(
    state: &State,
    model: &Model,
    active: Option<SessionId>,
    focus: Focus,
    area: Rect,
    usage_show_remaining: bool,
) -> Vec<Chip> {
    let entry = |label: String, command: &'static str, left: bool| {
        let width = u16::try_from(label.width()).unwrap_or(u16::MAX);
        Chip {
            command,
            label,
            left,
            x: 0,
            width,
        }
    };
    let mut present: Vec<Chip> = chip_entries(state, model, active, usage_show_remaining)
        .into_iter()
        .map(|(label, command)| entry(label, command, true))
        .collect();
    let queued = footer_queue_status(state, active);
    if !queued.is_empty() {
        present.push(entry(queued, "composer.queueInspect", false));
    }
    let status = bar_status(state, model, active, focus);
    if !status.is_empty() {
        present.push(entry(status, STATUS, false));
    }
    present.push(entry(NEWLINE_HINT.to_owned(), HINT, false));
    let gap = |chip: &Chip| {
        if chip.left {
            SEPARATOR.width() as u16
        } else {
            2
        }
    };
    let used = |present: &[Chip]| {
        present
            .iter()
            .map(|chip| chip.width.saturating_add(gap(chip)))
            .sum::<u16>()
    };
    for dropped in CHIP_DROP_ORDER {
        if used(&present) <= area.width {
            break;
        }
        present.retain(|chip| chip.command != dropped);
    }
    if used(&present) > area.width {
        return Vec::new();
    }
    let mut x = area.x;
    for chip in present.iter_mut().filter(|chip| chip.left) {
        chip.x = x;
        x += chip.width + gap(chip);
    }
    let right: u16 = present
        .iter()
        .filter(|chip| !chip.left)
        .map(|chip| chip.width + 2)
        .sum();
    let mut x = (area.right() + 2).saturating_sub(right);
    for chip in present.iter_mut().filter(|chip| !chip.left) {
        chip.x = x;
        x += chip.width + 2;
    }
    present
}

fn chip_entries(
    state: &State,
    model: &Model,
    active: Option<SessionId>,
    usage_show_remaining: bool,
) -> Vec<(String, &'static str)> {
    let Some(session) = active.and_then(|id| model.session(id)) else {
        return Vec::new();
    };
    let caps = model.capabilities.get(&session.account);
    let has = |pick: fn(&hl_core::Capabilities) -> bool| caps.is_some_and(pick);
    let config = model.configs.get(&session.id);
    let value =
        |pick: fn(&hl_core::SessionConfig) -> Option<&String>| config.and_then(pick).cloned();
    let ctx_label = model
        .token_usage
        .get(&session.id)
        .and_then(hl_core::TokenUsage::context_pct)
        .map(|pct| format!("ctx {pct:.0}%"));
    let fast_label = config
        .is_some_and(|cfg| cfg.fast)
        .then(|| "⚡fast".to_owned());
    let order = current_statusline(state);
    let mut out = Vec::new();
    for item in order {
        let entry = match item.as_str() {
            "account" => model
                .account(session.account)
                .map(|account| (account.display_name(), "composer.account")),
            "model" => {
                let any_models = has(|caps| !caps.models.is_empty())
                    || model.session_accounts().any(|a| {
                        model
                            .capabilities
                            .get(&a.id)
                            .is_some_and(|c| !c.models.is_empty())
                    });
                any_models
                    .then(|| {
                        value(|cfg| cfg.model.as_ref())
                            .or_else(|| state.last_model.clone())
                            .or_else(|| caps.and_then(|c| c.models.first().map(|m| m.id.clone())))
                            .unwrap_or_else(|| "model".into())
                    })
                    .map(|label| (label, "composer.model"))
            }
            "model-with-reasoning" => has(|caps| !caps.models.is_empty())
                .then(|| value(|cfg| cfg.model.as_ref()).or_else(|| state.last_model.clone()))
                .flatten()
                .map(|model| {
                    match value(|cfg| cfg.effort.as_ref()).or_else(|| state.last_effort.clone()) {
                        Some(effort) if !effort.is_empty() => format!("{model} {effort}"),
                        _ => model,
                    }
                })
                .map(|label| (label, "composer.model")),
            "tokens" => model
                .token_usage
                .get(&session.id)
                .map(|usage| usage.input_tokens.saturating_add(usage.output_tokens))
                .filter(|tokens| *tokens > 0)
                .map(|tokens| {
                    (
                        format!("{} tokens", ui::tokens(tokens)),
                        "inspector.context",
                    )
                }),
            "five-hour-limit" | "weekly-limit" => {
                let name = if item == "five-hour-limit" {
                    "5h"
                } else {
                    "Week"
                };
                model
                    .usage
                    .get(&session.account)
                    .into_iter()
                    .flat_map(hl_core::UsageState::windows)
                    .find(|window| ui::window_name(&window.label) == name)
                    .map(|window| {
                        let (pct, suffix) =
                            ui::usage_display(window.used_pct, usage_show_remaining);
                        (format!("{name} {pct:.0}% {suffix}"), "usage.open")
                    })
            }
            "effort" => {
                let any_efforts = has(|caps| !caps.efforts.is_empty())
                    || model.session_accounts().any(|a| {
                        model
                            .capabilities
                            .get(&a.id)
                            .is_some_and(|c| !c.efforts.is_empty())
                    });
                any_efforts
                    .then(|| {
                        value(|cfg| cfg.effort.as_ref())
                            .or_else(|| state.last_effort.clone())
                            .or_else(|| caps.and_then(|c| c.efforts.first().cloned()))
                            .unwrap_or_else(|| "effort".into())
                    })
                    .map(|effort| {
                        if effort == "effort" {
                            effort
                        } else {
                            format!("{effort} effort")
                        }
                    })
                    .map(|label| (label, "composer.effort"))
            }
            "speed" => Some((
                if config
                    .map(|cfg| cfg.fast)
                    .or(state.last_fast)
                    .unwrap_or(false)
                {
                    "fast speed"
                } else {
                    "standard speed"
                }
                .to_owned(),
                "composer.fast",
            )),
            "fast" => fast_label.clone().map(|label| (label, "composer.fast")),
            "mode" => has(|caps| !caps.modes.is_empty())
                .then(|| value(|cfg| cfg.mode.as_ref()))
                .flatten()
                .map(|label| (label, "composer.mode")),
            "permission" => has(|caps| !caps.permission_modes.is_empty())
                .then(|| value(|cfg| cfg.permission.as_ref()))
                .flatten()
                .map(|label| (label, "composer.permission")),
            "context" => ctx_label.clone().map(|label| (label, "inspector.context")),
            "cost" => model
                .token_usage
                .get(&session.id)
                .and_then(|usage| usage.cost_usd)
                .map(|cost| (format!("${cost:.2}"), "inspector.context")),
            "branch" => session
                .branch
                .as_ref()
                .map(|branch| (format!("⎇ {branch}"), "git.branch")),
            "cwd" => Some((paths::display(&session.cwd), "session.pwd")),
            "goal" => model.goals.get(&session.id).map(|goal| {
                let prefix = if goal.paused { "goal(paused)" } else { "goal" };
                let short: String = goal.objective.chars().take(18).collect();
                (format!("{prefix}: {short}"), "session.goal")
            }),
            _ => None,
        };
        if let Some(entry) = entry {
            out.push(entry);
        }
    }
    out
}

struct SlashEntry {
    name: String,
    title: String,
    command: Command,
    key: Option<String>,
}

fn slash_usage(name: &str) -> &'static str {
    match name {
        "side" | "steer" | "queue" | "compare" => " <prompt>",
        "queue-move" => " <position> <up|down|new-position>",
        "queue-remove" => " <position>",
        "research" => " <topic>",
        "grid" => " <count>",
        "spawn" => " [command]",
        "remote-attach" => " <host> [session[/pane]]",
        "broadcast" => " [command|on|off]",
        "orchestrate" => " [pane-number|off]",
        "compact" => " [instructions]",
        "review" => " [target]",
        "verify" => " [auto]",
        "goal" => " <text>",
        "cd" | "mention" | "add-dir" => " <path>",
        "rename" => " [title]",
        "tag" | "untag" | "filter-tag" => " [tag]",
        "note" => " [text]",
        "export" | "import" => " [path]",
        "handoff" => " <node|local>",
        "find" | "search-all" | "grep" | "recall" => " <text>",
        "commit" => " [message]",
        "worktree" => " [branch]",
        "statusline" => " [items]",
        "save-template" | "template" | "delete-template" => " [name]",
        _ => "",
    }
}

const SLASH_NAMES: &[(&str, &str)] = &[
    ("new", "session.new"),
    ("clear", "session.clear"),
    ("resume", "session.resume"),
    ("next", "session.next"),
    ("next-waiting", "session.nextAttention"),
    ("inbox", "session.inbox"),
    ("prev", "session.prev"),
    ("tree", "session.tree"),
    ("fork", "session.fork"),
    ("clone", "session.clone"),
    ("side", "session.side"),
    ("parent", "session.parent"),
    ("children", "session.children"),
    ("compare", "session.compare"),
    ("rewind", "session.rewind"),
    ("compact", "session.compact"),
    ("recap", "session.recap"),
    ("retry", "session.retry"),
    ("review", "session.review"),
    ("fix-review", "session.fixReview"),
    ("verify", "session.verify"),
    ("fix-verify", "session.fixVerify"),
    ("bug-catcher", "session.bugCatcher"),
    ("goal", "session.goal"),
    ("pwd", "session.pwd"),
    ("cd", "session.cd"),
    ("move", "session.move"),
    ("handoff", "session.handoff"),
    ("copy-path", "session.copyPath"),
    ("copy-open", "session.copyOpenCommand"),
    ("clipboard", "app.clipboardHistory"),
    ("init", "session.init"),
    ("rename", "session.rename"),
    ("scratch", "session.newScratch"),
    ("tag", "session.tag"),
    ("note", "session.note"),
    ("untag", "session.untag"),
    ("filter-tag", "sidebar.filterTag"),
    ("session", "session.info"),
    ("snooze", "session.snooze"),
    ("resume-at-reset", "session.resumeAtReset"),
    ("wake", "session.wake"),
    ("archive", "session.archive"),
    ("unarchive", "session.unarchive"),
    ("unarchive-last", "session.unarchiveLast"),
    ("archive-read", "sidebar.archiveRead"),
    ("delete", "session.delete"),
    ("export", "session.export"),
    ("import", "session.import"),
    ("copy", "transcript.copy"),
    ("copy-last", "transcript.copyLast"),
    ("verbose", "transcript.toggleVerbose"),
    ("work", "transcript.workVisibility"),
    ("thinking", "transcript.toggleThinking"),
    ("raw", "transcript.toggleRaw"),
    ("clear-view", "transcript.clearView"),
    ("search", "transcript.search"),
    ("search-all", "session.search"),
    ("recall", "session.recall"),
    ("diff", "review.open"),
    ("branch", "git.branch"),
    ("commit", "git.commit"),
    ("pull", "git.pull"),
    ("push", "git.push"),
    ("pr", "git.pr"),
    ("pr-approve", "git.prApprove"),
    ("pr-merge", "git.prMerge"),
    ("pr-auto-merge", "git.prAutoMerge"),
    ("pr-auto-merge-off", "git.prAutoMergeDisable"),
    ("pr-status", "git.prStatus"),
    ("pr-approve-head", "git.prApproveHead"),
    ("pr-merge-pinned", "git.prMergePinned"),
    ("pr-review", "git.prReview"),
    ("pr-watch", "git.prWatch"),
    ("worktree", "session.newWorktree"),
    ("finish-worktree", "session.finishWorktree"),
    ("model", "composer.model"),
    ("scoped-models", "composer.scopedModels"),
    ("effort", "composer.effort"),
    ("mode", "composer.mode"),
    ("plan", "composer.plan"),
    ("fast", "composer.fast"),
    ("vim", "composer.vim"),
    ("statusline", "composer.statusline"),
    ("presets", "composer.presets"),
    ("save-template", "composer.saveTemplate"),
    ("template", "composer.template"),
    ("delete-template", "composer.deleteTemplate"),
    ("stash", "composer.stash"),
    ("steer", "composer.steer"),
    ("queue", "composer.queue"),
    ("send-next", "composer.sendNext"),
    ("paste-inline", "composer.pasteInline"),
    ("send-queued", "composer.steerQueued"),
    ("queue-move", "composer.queueMove"),
    ("queue-remove", "composer.queueRemove"),
    ("queue-edit", "composer.queueEdit"),
    ("research", "composer.research"),
    ("mention", "composer.mention"),
    ("attach", "composer.attach"),
    ("permissions", "composer.permission"),
    ("pin", "sidebar.pin"),
    ("pin-project", "sidebar.pinProject"),
    ("project-icon", "sidebar.projectIcon"),
    ("move-up", "sidebar.moveSessionUp"),
    ("move-down", "sidebar.moveSessionDown"),
    ("reset-order", "sidebar.resetSessionOrder"),
    ("project-color", "sidebar.projectColor"),
    ("archive-project", "sidebar.archiveProject"),
    ("archived-projects", "sidebar.archivedProjects"),
    ("filter", "sidebar.filter"),
    ("recent-filters", "sidebar.filterHistory"),
    ("clear-filter", "sidebar.clearFilter"),
    ("context", "inspector.context"),
    ("mcp", "inspector.mcp"),
    ("tasks", "inspector.tasks"),
    ("stop", "turn.cancel"),
    ("stop-all", "terminal.stopAll"),
    ("skills", "inspector.skills"),
    ("memory", "inspector.memory"),
    ("hooks", "inspector.hooks"),
    ("plugins", "inspector.plugins"),
    ("doctor", "inspector.doctor"),
    ("scripts", "inspector.scripts"),
    ("add-dir", "project.add"),
    ("editor", "project.openInEditor"),
    ("usage", "usage.open"),
    ("refresh", "usage.refresh"),
    ("settings", "settings.open"),
    ("account", "accounts.switch"),
    ("accounts", "accounts.open"),
    ("login", "accounts.add"),
    ("logout", "accounts.logout"),
    ("reload", "app.reload"),
    ("warnings", "notices.warnings"),
    ("changelog", "app.changelog"),
    ("terminal", "terminal.newShell"),
    ("chat", "chat.toggle"),
    ("status-title", "app.statusTitle"),
    ("grid", "terminal.grid"),
    ("broadcast", "terminal.broadcast"),
    ("spawn", "terminal.spawn"),
    ("remote-attach", "terminal.attach"),
    ("orchestrate", "terminal.orchestrate"),
    ("pane", "terminal.focusPane"),
    ("pane-name", "terminal.renamePane"),
    ("goto", "terminal.goto"),
    ("machines", "terminal.machines"),
    ("popup", "terminal.popup"),
    ("rail", "terminal.toggleRail"),
    ("tab-bar", "terminal.toggleTabBar"),
    ("symbols", "terminal.toggleSymbols"),
    ("sidebar", "sidebar.toggle"),
    ("group", "sidebar.group"),
    ("open-at-last", "transcript.openAtLastMessage"),
    ("help", "help.open"),
    ("commands", "palette.open"),
    ("cli", "session.openInCli"),
    ("quit", "app.quit"),
];

const SLASH_ALIASES: &[(&str, &str)] = &[
    ("undo", "session.rewind"),
    ("cwd", "session.pwd"),
    ("name", "session.name"),
    ("find", "transcript.search"),
    ("grep", "session.search"),
    ("reasoning", "composer.effort"),
    ("cost", "inspector.context"),
    ("agents", "inspector.tasks"),
    ("subagents", "inspector.tasks"),
    ("ps", "inspector.tasks"),
    ("clean", "terminal.stopAll"),
    ("memories", "inspector.memory"),
    ("status", "usage.open"),
    ("theme", "settings.open"),
    ("language", "settings.open"),
    ("lang", "settings.open"),
    ("keybindings", "settings.open"),
    ("keymap", "settings.open"),
    ("config", "settings.open"),
    ("add-account", "accounts.add"),
    ("connect", "accounts.add"),
    ("split", "terminal.toggle"),
    ("shell", "terminal.newShell"),
    ("orchestrator", "terminal.orchestrate"),
    ("sync", "terminal.broadcast"),
    ("sessions", "sidebar.toggle"),
    ("hotkeys", "help.open"),
    ("palette", "palette.open"),
    ("exit", "app.quit"),
    ("templates", "composer.template"),
];

fn builtin_slash_entry(
    name: &str,
    id: &str,
    registry: &Registry,
    keymap: &Keymap,
) -> Option<SlashEntry> {
    let spec = registry.get(id)?;
    let command = match name {
        "theme" => Command::with_arg(id, "theme"),
        "language" | "lang" => Command::with_arg(id, "language"),
        "keybindings" | "keymap" => Command::with_arg(id, "keybindings"),
        _ => Command::new(id),
    };
    Some(SlashEntry {
        name: name.to_owned(),
        title: spec.title.clone(),
        command,
        key: keymap.key_for(id).map(|key| key.to_string()),
    })
}

fn builtin_slash_name(name: &str) -> bool {
    SLASH_NAMES
        .iter()
        .chain(SLASH_ALIASES)
        .any(|(builtin, _)| name.eq_ignore_ascii_case(builtin))
}

fn slash_query(state: &State) -> Option<&str> {
    let [line] = state.input.lines() else {
        return None;
    };
    line.strip_prefix('/')
        .filter(|query| !query.contains(char::is_whitespace))
}

fn slash_entries(
    query: &str,
    model: &Model,
    active: Option<SessionId>,
    registry: &Registry,
    keymap: &Keymap,
) -> Vec<SlashEntry> {
    let query = fold_search_text(query);
    let aliases = SLASH_NAMES
        .iter()
        .filter_map(|&(name, id)| builtin_slash_entry(name, id, registry, keymap));
    let project = active
        .and_then(|id| model.prompt_commands.get(&id))
        .into_iter()
        .flatten()
        .filter_map(|slash| {
            if builtin_slash_name(&slash.name) {
                return None;
            }
            Some(SlashEntry {
                name: slash.name.clone(),
                title: slash.description.clone(),
                command: Command::with_arg("composer.slash", slash.name.clone()),
                key: None,
            })
        });
    let native = active
        .and_then(|id| model.session(id))
        .and_then(|session| model.capabilities.get(&session.account))
        .into_iter()
        .flat_map(|caps| &caps.slash_commands)
        .filter_map(|slash| {
            let name = slash.name.trim().trim_start_matches('/');
            if name.is_empty() || name.contains('.') || builtin_slash_name(name) {
                return None;
            }
            Some(SlashEntry {
                name: name.to_owned(),
                title: slash.description.clone(),
                command: Command::with_arg("composer.slash", name),
                key: None,
            })
        });
    let exact_alias = if query.is_empty() {
        None
    } else {
        SLASH_ALIASES
            .iter()
            .find(|(name, _)| query.eq_ignore_ascii_case(name))
            .map(|(_, id)| *id)
    };
    let mut seen = HashSet::new();
    let mut entries: Vec<_> = aliases
        .chain(project)
        .chain(native)
        .filter(|entry| fold_search_text(&entry.name).contains(&query))
        .filter(|entry| seen.insert(fold_search_text(&entry.name)))
        .collect();
    if let Some(alias_target) = exact_alias
        && !entries.iter().any(|entry| entry.command.id == alias_target)
        && let Some((alias, _)) = SLASH_ALIASES
            .iter()
            .find(|(name, _)| query.eq_ignore_ascii_case(name))
        && let Some(mut entry) = builtin_slash_entry(alias, alias_target, registry, keymap)
    {
        if let Some((canonical, _)) = SLASH_NAMES.iter().find(|(_, id)| *id == alias_target) {
            entry.name = (*canonical).to_owned();
        }
        entries.push(entry);
    }
    entries.sort_by_key(|entry| {
        let name = fold_search_text(&entry.name);
        let exact = name == query || exact_alias.is_some_and(|id| entry.command.id == id);
        (!exact, !name.starts_with(&query))
    });
    entries
}

fn choose_slash(state: &mut State, entries: Vec<SlashEntry>, index: usize) -> Vec<Action> {
    let index = index.min(entries.len().saturating_sub(1));
    let Some(entry) = entries.into_iter().nth(index) else {
        return Vec::new();
    };
    run_slash(state, entry)
}

fn run_slash(state: &mut State, entry: SlashEntry) -> Vec<Action> {
    reset_input(state);
    vec![Action::Command(entry.command)]
}

fn slash_bounds(layout: &Layout, count: usize) -> Rect {
    let width = layout.composer.width.min(64);
    let height = (count.clamp(1, 8) as u16 + 2).min(layout.composer.y);
    Rect::new(layout.composer.x, layout.composer.y - height, width, height)
}

fn slash_start(selected: usize, inner: Rect) -> usize {
    (selected + 1).saturating_sub(usize::from(inner.height))
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    if let Some(modal) = state.modal {
        view_modal(state, modal, cx, area, buf);
        return;
    }
    let Some(selected) = state.slash else {
        return;
    };
    let entries = slash_entries(
        slash_query(state).unwrap_or(""),
        cx.model,
        cx.active,
        cx.commands,
        cx.keymap,
    );
    let panel = slash_bounds(cx.layout, entries.len());
    if panel.is_empty() {
        return;
    }
    let Some(inner) = ui::panel(panel, buf, "Slash commands", cx.theme) else {
        return;
    };
    if entries.is_empty() {
        buf.set_stringn(
            inner.x,
            inner.y,
            "No commands match",
            inner.width as usize,
            cx.theme.fg(Role::TextMuted),
        );
    }
    let first = slash_start(selected, inner);
    for (index, entry) in entries
        .into_iter()
        .enumerate()
        .skip(first)
        .take(usize::from(inner.height))
    {
        let y = inner.y + (index - first) as u16;
        let style = if index == selected {
            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
        } else {
            cx.theme.fg(Role::Text)
        };
        buf.set_style(Rect::new(inner.x, y, inner.width, 1), style);
        let key_width = entry
            .key
            .as_deref()
            .map(UnicodeWidthStr::width)
            .unwrap_or(0) as u16;
        let reserved = if key_width == 0 { 0 } else { key_width + 1 };
        let label_width = inner.width.saturating_sub(reserved);
        buf.set_stringn(
            inner.x,
            y,
            format!(
                "/{}{}  {}",
                entry.name,
                slash_usage(&entry.name),
                entry.title
            ),
            label_width as usize,
            style,
        );
        if let Some(key) = entry.key
            && key_width < inner.width
        {
            buf.set_stringn(inner.right() - key_width, y, key, key_width as usize, style);
        }
    }
}

fn view_modal(state: &State, modal: Modal, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let preview = matches!(modal, Modal::StatusLine { .. }).then(|| {
        let chips: Vec<String> = chip_entries(state, cx.model, cx.active, cx.usage_show_remaining)
            .into_iter()
            .map(|(label, _)| label)
            .collect();
        if chips.is_empty() {
            "Preview: (empty)".to_owned()
        } else {
            format!("Preview: {}", chips.join("  "))
        }
    });
    let (title, hint, rows, cursor): (&str, &str, Vec<String>, usize) = match modal {
        Modal::ScopedModels { cursor } => {
            let models = all_known_models(cx.model, cx.active);
            let rows = if models.is_empty() {
                vec!["No models available for current accounts.".into()]
            } else {
                models
                    .iter()
                    .map(|id| {
                        let mark = match state.scoped_models.iter().position(|m| m == id) {
                            Some(pos) => format!("[x #{}]", pos + 1),
                            None => "[ ]   ".into(),
                        };
                        format!("{mark}  {id}")
                    })
                    .collect()
            };
            (
                "Scoped models (cycle order)",
                "Space toggle · Alt+Up/Down reorder · Ctrl+A all · Ctrl+X clear · Ctrl+S save",
                rows,
                cursor,
            )
        }
        Modal::StatusLine { cursor } => {
            let active = current_statusline(state);
            let rows = STATUSLINE_ITEMS
                .iter()
                .map(|(id, desc)| {
                    let mark = match active.iter().position(|item| item == id) {
                        Some(pos) => format!("[x #{}]", pos + 1),
                        None => "[ ]   ".into(),
                    };
                    format!("{mark}  {id:<21} {desc}")
                })
                .collect();
            (
                "Command bar",
                "Space show/hide · Left/Right move · R reset · Enter save · Esc close",
                rows,
                cursor,
            )
        }
        Modal::Presets { cursor } => {
            let rows = if state.presets.is_empty() {
                vec![
                    "No presets saved yet. Press S to save current config or N for a prompt."
                        .into(),
                ]
            } else {
                state
                    .presets
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let summary = match &p.prompt {
                            Some(prompt) => format!("prompt: {prompt}"),
                            None => format!(
                                "config: {} · {}",
                                p.model.as_deref().unwrap_or("default"),
                                p.effort.as_deref().unwrap_or("default")
                            ),
                        };
                        format!("[{}] {}  ·  {summary}", i + 1, p.name)
                    })
                    .collect()
            };
            (
                "Presets",
                "1-9 / Enter run · S save config · N save prompt · D delete · Esc close",
                rows,
                cursor,
            )
        }
    };
    let extra: u16 = if preview.is_some() { 1 } else { 0 };
    let panel = ui::centered(area, 84, rows.len().clamp(1, 14) as u16 + 4 + extra);
    let Some(inner) = ui::panel(panel, buf, title, cx.theme) else {
        return;
    };
    let body = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(1 + extra),
    );
    if let Some(preview) = preview
        && inner.height > 3
    {
        buf.set_stringn(
            inner.x + 1,
            inner.bottom() - 2,
            preview,
            usize::from(inner.width.saturating_sub(1)),
            cx.theme.fg(Role::Accent),
        );
    }
    let cursor = cursor.min(rows.len().saturating_sub(1));
    let first = slash_start(cursor, body);
    for (y, (index, line)) in (body.y..body.bottom()).zip(rows.into_iter().enumerate().skip(first))
    {
        let style = if index == cursor {
            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
        } else {
            cx.theme.fg(Role::Text)
        };
        buf.set_style(Rect::new(body.x, y, body.width, 1), style);
        buf.set_stringn(
            body.x + 1,
            y,
            line,
            usize::from(body.width.saturating_sub(1)),
            style,
        );
    }
    if inner.height > 1 {
        buf.set_stringn(
            inner.x + 1,
            inner.bottom() - 1,
            hint,
            usize::from(inner.width.saturating_sub(1)),
            cx.theme.fg(Role::TextFaint),
        );
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    let actions = update_inner(state, msg, cx);
    if state
        .accepted_suggestion
        .as_ref()
        .is_some_and(|suggestion| state.input.lines().join("\n") != *suggestion)
    {
        state.accepted_suggestion = None;
    }
    if is_empty(state) {
        state.suppress_input_shortcuts = false;
    }
    state.input_revision = state.input_revision.wrapping_add(1);
    actions
}

#[cfg(test)]
mod tests {
    use super::{
        Msg, VimMode, apply_prefs, prompt_suggestion_width, wrap_prompt_suggestion, write_prefs,
    };
    use crate::app::{Action, Effect, Focus, update};
    use crate::clipboard::Clip;
    use crate::commands::Command;
    use crate::prefs::Prefs;
    use crate::testing::{booted, press, render, type_text};
    use hl_core::{
        AgentEvent, Attachment, EngineCommand, EngineEvent, ReviewTarget, SessionId,
        SessionSetting, SessionStatus, StopReason, TurnQueueEntry, TurnQueueId, TurnQueueKind,
    };
    use ratatui::crossterm::event::{MouseEvent, MouseEventKind};
    use std::path::PathBuf;

    fn queued_prompt_effect(effects: Vec<Effect>) -> (String, Vec<Attachment>) {
        let [
            Effect::Engine(EngineCommand::QueuePrompt {
                text, attachments, ..
            }),
        ] = effects.as_slice()
        else {
            panic!("expected one host queued prompt effect: {effects:?}");
        };
        (text.clone(), attachments.clone())
    }

    fn assert_queued_host_prompt(effects: Vec<Effect>) {
        let _ = queued_prompt_effect(effects);
    }

    fn assert_steer_queued_effect(effects: Vec<Effect>, session: SessionId) {
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Engine(EngineCommand::SteerQueuedPrompt {
                    session: queued_session,
                    ..
                })] if *queued_session == session
            ),
            "expected one atomic queued-steer effect: {effects:?}"
        );
    }

    #[test]
    fn a_cached_composer_frame_matches_a_fresh_render() {
        use crate::app::AppState;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::buffer::Buffer;
        type Step = fn(&mut AppState);
        fn draw(terminal: &mut Terminal<TestBackend>, state: &AppState) -> Buffer {
            terminal
                .draw(|frame| crate::app::view(state, frame))
                .unwrap();
            terminal.backend().buffer().clone()
        }
        fn fresh(steps: &[Step]) -> Buffer {
            let mut state = booted(120, 40);
            for step in steps {
                step(&mut state);
            }
            let (width, height) = state.size;
            draw(
                &mut Terminal::new(TestBackend::new(width, height)).unwrap(),
                &state,
            )
        }
        let steps: [Step; 5] = [
            |state| {
                update(state, Action::Focus(Focus::Transcript));
            },
            |state| {
                update(state, Action::Focus(Focus::Composer));
                update(state, Action::Paste("abcdefghij ".repeat(400)));
            },
            |state| {
                update(state, Action::Focus(Focus::Transcript));
            },
            |state| {
                update(state, Action::Focus(Focus::Composer));
                type_text(state, "xyz");
            },
            |state| {
                update(state, Action::Resize(90, 30));
            },
        ];
        let mut warm = booted(120, 40);
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        let mut previous = draw(&mut terminal, &warm);
        assert_eq!(draw(&mut terminal, &warm), previous);
        assert_eq!(fresh(&[]), previous);
        for (done, step) in steps.iter().enumerate() {
            step(&mut warm);
            if warm.size
                != (
                    terminal.backend().buffer().area.width,
                    terminal.backend().buffer().area.height,
                )
            {
                terminal = Terminal::new(TestBackend::new(warm.size.0, warm.size.1)).unwrap();
                draw(&mut terminal, &warm);
            }
            let frame = draw(&mut terminal, &warm);
            assert_ne!(frame, previous, "step {done} changes the frame");
            assert_eq!(draw(&mut terminal, &warm), frame);
            assert_eq!(frame, fresh(&steps[..=done]), "step {done}");
            previous = frame;
        }
        assert!(render(&warm).contains("xyz"));
    }

    #[test]
    fn the_footer_opens_the_active_accounts_model_picker() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton};
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let screen = render(&state);
        let (row, controls) = screen
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains("codex-large"))
            .unwrap();
        assert!(
            controls.contains('│'),
            "the controls sit inside the composer frame"
        );
        let model = controls[..controls.find("codex-large").unwrap()]
            .chars()
            .count();
        update(
            &mut state,
            Action::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: model as u16,
                row: row as u16,
                modifiers: KeyModifiers::NONE,
            }),
        );
        assert!(render(&state).contains("codex-small"));
        assert!(render(&state).contains("claude-large"));
        press(&mut state, "down");
        let effects = press(&mut state, "enter");
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::SetSessionConfig {
                session: state.model.active.unwrap(),
                setting: SessionSetting::Model("codex-small".into()),
            }))
        );
        assert!(effects.contains(&Effect::SavePrefs));
        assert_eq!(state.prefs().last_model.as_deref(), Some("codex-small"));
    }

    #[test]
    fn model_picker_switches_account_for_models_on_other_accounts_and_remembers_last_model() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        let active = state.model.active.unwrap();
        let claude = state
            .model
            .accounts
            .iter()
            .find(|a| a.display_name() == "Claude main")
            .unwrap()
            .id;
        assert_ne!(state.model.session(active).unwrap().account, claude);

        press(&mut state, "alt+p");
        type_text(&mut state, "claude-large");
        let effects = press(&mut state, "enter");
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::SwitchAccount {
                session: active,
                account: claude,
            }))
        );
        assert_eq!(state.prefs().last_model.as_deref(), Some("claude-large"));
    }

    #[test]
    fn clicking_the_queue_indicator_opens_queue_actions() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton};
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "follow-up");
        assert_queued_host_prompt(press(&mut state, "tab"));
        let screen = render(&state);
        let (row, line) = screen
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains("1 queued"))
            .unwrap();
        let column = line[..line.find("1 queued").unwrap()].chars().count() as u16;
        update(
            &mut state,
            Action::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row: row as u16,
                modifiers: KeyModifiers::NONE,
            }),
        );
        assert!(render(&state).contains("Queued follow-ups"));
    }

    #[test]
    fn the_prompt_bar_shows_model_effort_speed_and_the_line_break_key() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let screen = render(&state);
        let bar = screen
            .lines()
            .find(|line| line.contains("codex-large"))
            .unwrap();
        assert!(
            bar.contains("codex-large · high effort · ctx 51% · standard speed"),
            "{bar}"
        );
        assert!(bar.trim_end().ends_with("Alt+Enter new line │"), "{bar}");
        for gone in ["Codex work", "build", "read-only", "⋯", "↑"] {
            assert!(!bar.contains(gone), "{bar}");
        }
        assert!(
            screen.lines().last().unwrap().trim_start().starts_with('╰'),
            "nothing is drawn under the prompt box:\n{screen}"
        );
        let session = state.model.active.unwrap();
        let mut config = state.model.configs[&session].clone();
        config.fast = true;
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionConfig { session, config }),
        );
        assert!(render(&state).contains("ctx 51% · fast speed"));

        type_text(&mut state, "first");
        assert!(press(&mut state, "alt+enter").is_empty());
        type_text(&mut state, "second");
        let screen = render(&state);
        assert!(screen.contains("first") && screen.contains("second"));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session: state.model.active.unwrap(),
                text: "first\nsecond".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn prompt_suggestions_are_shown_accepted_dismissed_and_withdrawn() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("Run the focused tests".into()),
            }),
        );
        assert!(render(&state).contains("Run the focused tests · Tab"));

        press(&mut state, "tab");
        assert!(!render(&state).contains("SHELL!"));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "Run the focused tests".into(),
                attachments: Vec::new(),
            })]
        );
        assert!(!render(&state).contains("Run the focused tests · Tab"));
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::UserMessage("Run the focused tests".into()),
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        assert!(!state.model.prompt_suggestions.contains_key(&session));

        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("Commit the verified fix".into()),
            }),
        );
        assert!(render(&state).contains("Commit the verified fix · Tab"));
        press(&mut state, "esc");
        assert!(!render(&state).contains("Commit the verified fix"));

        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("Open a follow-up chat".into()),
            }),
        );
        assert!(render(&state).contains("Open a follow-up chat · Tab"));
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: None,
            }),
        );
        assert!(!render(&state).contains("Open a follow-up chat"));
    }

    #[test]
    fn prompt_suggestion_wrapping_counts_the_cursor_only_on_the_first_row() {
        assert_eq!(
            wrap_prompt_suggestion("\n1234567890", 10),
            vec![String::new(), "1234567890".to_owned()]
        );
        assert_eq!(
            wrap_prompt_suggestion("123456789\n1234567890", 10),
            vec!["123456789".to_owned(), "1234567890".to_owned()]
        );
    }

    #[test]
    fn narrow_prompt_suggestions_wrap_into_the_expanded_composer() {
        let mut state = booted(50, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        let suggestion =
            "Inspect the changes and run the tests, then commit the fix and open the pull request";
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some(suggestion.into()),
            }),
        );
        let width = prompt_suggestion_width(state.layout.composer.width);
        let rows = wrap_prompt_suggestion(suggestion, width);
        assert!(rows.len() > 1, "rows={rows:?} width={width}");
        assert!(state.layout.input.height as usize >= rows.len());
        let screen = render(&state);
        for row in rows.iter().filter(|row| !row.trim().is_empty()) {
            assert!(screen.contains(row.trim()), "missing {row:?} in {screen}");
        }
    }

    #[test]
    fn oversized_prompt_suggestions_are_not_offered_partially() {
        let mut state = booted(50, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        let suggestion = "hidden instructions ".repeat(40);
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some(suggestion.clone()),
            }),
        );
        assert!(!render(&state).contains("hidden instructions"));
        assert!(press(&mut state, "tab").is_empty());
        assert_ne!(state.composer.input.lines().join("\n"), suggestion);
    }

    #[test]
    fn short_composers_do_not_offer_partially_visible_suggestions() {
        let mut state = booted(50, 8);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        let suggestion = "Inspect the changes and run the tests, then commit the fix and open the pull request. Verify every edge case before merging the final implementation details, including narrow panes, multiline ghost text, keyboard dismissal, and shell-form prompt handling";
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some(suggestion.into()),
            }),
        );
        let rows = wrap_prompt_suggestion(
            suggestion,
            prompt_suggestion_width(state.layout.composer.width),
        );
        assert!(rows.len() > usize::from(state.layout.input.height));
        assert!(!render(&state).contains("Inspect the changes"));
        assert!(press(&mut state, "tab").is_empty());
        assert_ne!(state.composer.input.lines().join("\n"), suggestion);
    }

    #[test]
    fn escape_dismisses_a_prompt_suggestion_while_the_turn_is_running() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        state.model.status.insert(session, SessionStatus::Running);
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("Run tests".into()),
            }),
        );
        assert!(render(&state).contains("Run tests · Tab"));
        assert!(press(&mut state, "esc").is_empty());
        assert!(!render(&state).contains("Run tests · Tab"));
        assert_eq!(
            state
                .composer
                .dismissed_suggestions
                .get(&session)
                .map(String::as_str),
            Some("Run tests")
        );
    }

    #[test]
    fn escape_closes_git_review_before_dismissing_a_prompt_suggestion() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("Run tests".into()),
            }),
        );
        update(&mut state, Action::Command(Command::new("review.open")));
        assert!(crate::review::captures_input(&state.review));

        press(&mut state, "esc");
        assert!(!crate::review::captures_input(&state.review));
        assert!(render(&state).contains("Run tests · Tab"));
    }

    #[test]
    fn repeated_prompt_suggestions_reappear_after_withdrawal_or_new_turn() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("Run tests".into()),
            }),
        );
        assert!(render(&state).contains("Run tests · Tab"));
        press(&mut state, "esc");
        assert!(!render(&state).contains("Run tests · Tab"));

        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("Run tests".into()),
            }),
        );
        assert!(!render(&state).contains("Run tests · Tab"));

        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: None,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("Run tests".into()),
            }),
        );
        assert!(render(&state).contains("Run tests · Tab"));

        press(&mut state, "esc");
        assert!(!render(&state).contains("Run tests · Tab"));
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Running,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("Run tests".into()),
            }),
        );
        assert!(render(&state).contains("Run tests · Tab"));
    }

    #[test]
    fn a_submitted_suggestion_can_reappear_on_the_next_turn() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("Run tests".into()),
            }),
        );
        press(&mut state, "tab");
        assert!(matches!(
            press(&mut state, "enter").as_slice(),
            [Effect::Engine(EngineCommand::Prompt { text, .. })] if text == "Run tests"
        ));
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("Run tests".into()),
            }),
        );
        assert!(render(&state).contains("Run tests · Tab"));
    }

    #[test]
    fn queued_accepted_shell_suggestions_do_not_expand_input_shortcuts() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("!echo queued-remote".into()),
            }),
        );
        press(&mut state, "tab");
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Running,
            }),
        );
        press(&mut state, "tab");

        let ((owner, _), payload) = state
            .composer
            .pending_shared_payloads
            .iter()
            .find(|((owner, _), _)| *owner == session)
            .expect("accepted suggestion is queued");
        assert_eq!(*owner, session);
        assert!(!payload.expand_shortcuts);
        assert!(
            state
                .composer
                .shared_queues
                .get(&session)
                .is_some_and(|queue| queue
                    .iter()
                    .any(|entry| entry.text.as_ref() == "!echo queued-remote"))
        );
    }

    #[test]
    fn clearing_an_edited_suggestion_restores_shell_shortcuts() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("!echo remote-edit".into()),
            }),
        );
        press(&mut state, "tab");
        press(&mut state, "backspace");
        press(&mut state, "ctrl+u");
        type_text(&mut state, "!echo local-after-edit");
        assert!(render(&state).contains("SHELL!"));
        assert!(matches!(
            press(&mut state, "enter").as_slice(),
            [Effect::RunShellCommand { command, .. }] if command == "echo local-after-edit"
        ));
    }

    #[test]
    fn escape_dismisses_prompt_suggestions_in_vim_normal_mode() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        state.composer.vim_enabled = true;
        state.composer.vim_mode = VimMode::Normal;
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("Dismiss in normal mode".into()),
            }),
        );
        assert!(render(&state).contains("Dismiss in normal mode · Tab"));
        press(&mut state, "esc");
        assert!(!render(&state).contains("Dismiss in normal mode"));
    }

    #[test]
    fn accepted_prompt_suggestions_do_not_expand_input_shortcuts() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("!echo remote-shell".into()),
            }),
        );
        press(&mut state, "tab");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "!echo remote-shell".into(),
                attachments: Vec::new(),
            })]
        );

        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("!echo remote-edit".into()),
            }),
        );
        press(&mut state, "tab");
        press(&mut state, "backspace");
        assert!(matches!(
            press(&mut state, "enter").as_slice(),
            [Effect::Engine(EngineCommand::Prompt { text, .. })]
                if text == "!echo remote-edi"
        ));

        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("!echo remote-clear".into()),
            }),
        );
        press(&mut state, "tab");
        press(&mut state, "ctrl+u");
        type_text(&mut state, "!echo local-shell");
        assert!(render(&state).contains("SHELL!"));
        assert!(matches!(
            press(&mut state, "enter").as_slice(),
            [Effect::RunShellCommand { command, .. }] if command == "echo local-shell"
        ));
    }

    #[test]
    fn accepted_slash_suggestions_are_sent_as_prompt_text() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("/clear".into()),
            }),
        );
        assert!(press(&mut state, "tab").is_empty());
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "/clear".into(),
                attachments: Vec::new(),
            })]
        );

        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        press(&mut state, "up");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "/clear".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn history_search_preserves_literal_suggestions() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session,
                suggestion: Some("/clear".into()),
            }),
        );
        press(&mut state, "tab");
        press(&mut state, "enter");
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );

        press(&mut state, "ctrl+r");
        press(&mut state, "enter");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "/clear".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn literal_suggestions_survive_prompt_history_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prompt-history.jsonl");
        crate::prompt_history::append(&path, "/clear", true).unwrap();
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        state
            .model
            .transcripts
            .get_mut(&session)
            .unwrap()
            .items
            .clear();
        save_prompts(&mut state);
        update(
            &mut state,
            Action::Composer(Msg::PromptHistoryLoaded(crate::prompt_history::load(&path))),
        );

        press(&mut state, "up");
        let effects = press(&mut state, "enter");
        assert!(effects.contains(&Effect::Engine(EngineCommand::Prompt {
            session,
            text: "/clear".into(),
            attachments: Vec::new(),
        })));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Engine(EngineCommand::ClearSession { .. })))
        );
    }

    #[test]
    fn cancelled_background_restores_literal_suggestion_through_history() {
        let mut state = booted(100, 30);
        let source = state.model.active.unwrap();
        let other = state
            .model
            .sessions()
            .find(|session| session.id != source)
            .unwrap()
            .id;
        state
            .model
            .status
            .insert(source, hl_core::SessionStatus::Running);
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptSuggestion {
                session: source,
                suggestion: Some("/clear".into()),
            }),
        );
        press(&mut state, "tab");
        assert_queued_host_prompt(press(&mut state, "tab"));
        press(&mut state, "up");

        update(&mut state, Action::SelectSession(other));
        update(&mut state, Action::Composer(Msg::TurnCancelled(source)));
        update(&mut state, Action::SelectSession(source));
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session: source,
                status: SessionStatus::Idle,
            }),
        );
        press(&mut state, "down");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session: source,
                text: "/clear".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn recalled_project_commands_still_expand() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptCommands {
                session,
                commands: vec![hl_core::PromptCommand {
                    name: "audit".into(),
                    description: "Audit a change".into(),
                    prompt: "Audit $ARGUMENTS carefully".into(),
                }],
            }),
        );
        state
            .composer
            .saved_prompts
            .push_back("/audit this change".into());
        state
            .model
            .transcripts
            .get_mut(&session)
            .unwrap()
            .items
            .clear();

        press(&mut state, "up");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "Audit this change carefully".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn active_transcript_slash_prompts_recall_as_literal_text() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        state
            .model
            .transcripts
            .get_mut(&session)
            .unwrap()
            .push_user("/clear");

        press(&mut state, "up");
        let effects = press(&mut state, "enter");
        assert!(effects.contains(&Effect::Engine(EngineCommand::Prompt {
            session,
            text: "/clear".into(),
            attachments: Vec::new(),
        })));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Engine(EngineCommand::ClearSession { .. })))
        );
    }

    #[test]
    fn indented_transcript_commands_recall_as_literal_text() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        state
            .model
            .transcripts
            .get_mut(&session)
            .unwrap()
            .push_user("  /clear");

        press(&mut state, "up");
        let effects = press(&mut state, "enter");
        assert!(effects.contains(&Effect::Engine(EngineCommand::Prompt {
            session,
            text: "/clear".into(),
            attachments: Vec::new(),
        })));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Engine(EngineCommand::ClearSession { .. })))
        );
    }

    #[test]
    fn cross_chat_builtin_commands_recall_as_literal_text() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        let other = state
            .model
            .sessions()
            .find(|meta| meta.id != session)
            .unwrap()
            .id;
        state
            .model
            .transcripts
            .get_mut(&other)
            .unwrap()
            .push_user("/clear");
        save_prompts(&mut state);
        update(
            &mut state,
            Action::Composer(Msg::PromptHistoryLoaded(vec![
                crate::prompt_history::Entry::plain("/clear"),
            ])),
        );
        state
            .model
            .transcripts
            .get_mut(&session)
            .unwrap()
            .items
            .clear();

        press(&mut state, "ctrl+r");
        type_text(&mut state, "/clear");
        press(&mut state, "enter");
        let effects = press(&mut state, "enter");
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::Prompt {
                session,
                text: "/clear".into(),
                attachments: Vec::new(),
            })),
            "{effects:?}"
        );
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Engine(EngineCommand::ClearSession { .. })))
        );
    }

    #[test]
    fn transcript_commands_with_arguments_found_in_history_recall_as_literal_text() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        let other = state
            .model
            .sessions()
            .find(|meta| meta.id != session)
            .unwrap()
            .id;
        state
            .model
            .transcripts
            .get_mut(&other)
            .unwrap()
            .push_user("/clear example");

        press(&mut state, "ctrl+r");
        type_text(&mut state, "/clear example");
        press(&mut state, "enter");
        let effects = press(&mut state, "enter");
        assert!(effects.contains(&Effect::Engine(EngineCommand::Prompt {
            session,
            text: "/clear example".into(),
            attachments: Vec::new(),
        })));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Engine(EngineCommand::ClearSession { .. })))
        );
    }

    #[test]
    fn saved_shell_commands_still_run_despite_a_transcript_match() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        let other = state
            .model
            .sessions()
            .find(|meta| meta.id != session)
            .unwrap()
            .id;
        state
            .model
            .transcripts
            .get_mut(&other)
            .unwrap()
            .push_user("!echo hi");
        save_prompts(&mut state);
        update(
            &mut state,
            Action::Composer(Msg::PromptHistoryLoaded(vec![
                crate::prompt_history::Entry::plain("!echo hi"),
            ])),
        );
        state
            .model
            .transcripts
            .get_mut(&session)
            .unwrap()
            .items
            .clear();

        press(&mut state, "ctrl+r");
        type_text(&mut state, "!echo hi");
        press(&mut state, "enter");
        assert!(!state.composer.suppress_input_shortcuts);
        let effects = press(&mut state, "enter");
        assert!(effects.contains(&Effect::RunShellCommand {
            session,
            cwd: state.model.session(session).unwrap().cwd.clone(),
            command: "echo hi".into(),
            local_only: false,
        }));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Engine(EngineCommand::Prompt { .. })))
        );
    }

    #[test]
    fn attached_commands_are_saved_and_recalled_as_literal_text() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        save_prompts(&mut state);
        type_text(&mut state, "/clear example");
        state
            .composer
            .attachments
            .push(Attachment::File("/tmp/error.log".into()));
        let effects = press(&mut state, "enter");
        assert!(effects.contains(&Effect::AppendPromptHistory("/clear example".into(), true)));
        assert!(effects.contains(&Effect::Engine(EngineCommand::Prompt {
            session,
            text: "/clear example".into(),
            attachments: vec![Attachment::File("/tmp/error.log".into())],
        })));

        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );

        press(&mut state, "ctrl+r");
        type_text(&mut state, "/clear example");
        press(&mut state, "enter");
        assert!(state.composer.suppress_input_shortcuts);
        let effects = press(&mut state, "enter");
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::Prompt {
                session,
                text: "/clear example".into(),
                attachments: Vec::new(),
            })),
            "{effects:?}"
        );
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Engine(EngineCommand::ClearSession { .. })))
        );
    }

    #[test]
    fn attached_bare_commands_are_saved_as_literal_text() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        save_prompts(&mut state);
        type_text(&mut state, "/clear");
        state
            .composer
            .attachments
            .push(Attachment::File("/tmp/error.log".into()));
        let effects = press(&mut state, "ctrl+enter");
        assert!(effects.contains(&Effect::AppendPromptHistory("/clear".into(), true)));
        assert!(effects.contains(&Effect::Engine(EngineCommand::Prompt {
            session,
            text: "/clear".into(),
            attachments: vec![Attachment::File("/tmp/error.log".into())],
        })));
    }

    #[test]
    fn executable_bare_commands_do_not_erase_literal_history_evidence() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        save_prompts(&mut state);
        type_text(&mut state, "/clear");
        state
            .composer
            .attachments
            .push(Attachment::File("/tmp/error.log".into()));
        let effects = press(&mut state, "ctrl+enter");
        assert!(effects.contains(&Effect::AppendPromptHistory("/clear".into(), true)));
        assert!(state.composer.literal_prompt_entries.contains("/clear"));

        type_text(&mut state, "/clear");
        let effects = press(&mut state, "ctrl+enter");
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::ClearSession {
                session: state.model.active.unwrap(),
            }))
        );
        assert!(state.composer.literal_prompt_entries.contains("/clear"));
    }

    #[test]
    fn saved_shell_commands_still_run_when_the_current_chat_matches() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        state
            .model
            .transcripts
            .get_mut(&session)
            .unwrap()
            .push_user("!echo hi");
        save_prompts(&mut state);
        update(
            &mut state,
            Action::Composer(Msg::PromptHistoryLoaded(vec![
                crate::prompt_history::Entry::plain("!echo hi"),
            ])),
        );

        press(&mut state, "ctrl+r");
        type_text(&mut state, "!echo hi");
        press(&mut state, "enter");
        assert!(!state.composer.suppress_input_shortcuts);
        let effects = press(&mut state, "enter");
        assert!(effects.contains(&Effect::RunShellCommand {
            session,
            cwd: state.model.session(session).unwrap().cwd.clone(),
            command: "echo hi".into(),
            local_only: false,
        }));
    }

    #[test]
    fn saved_commands_expand_despite_an_indented_transcript_match() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptCommands {
                session,
                commands: vec![hl_core::PromptCommand {
                    name: "audit".into(),
                    description: "Audit a change".into(),
                    prompt: "Audit $ARGUMENTS carefully".into(),
                }],
            }),
        );
        {
            let transcript = state.model.transcripts.get_mut(&session).unwrap();
            transcript.items.clear();
            transcript.push_user("  /audit this change");
        }
        state
            .composer
            .saved_prompts
            .push_back("/audit this change".into());

        press(&mut state, "up");
        press(&mut state, "up");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "Audit this change carefully".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn prepending_a_command_to_recalled_prose_still_expands() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptCommands {
                session,
                commands: vec![hl_core::PromptCommand {
                    name: "audit".into(),
                    description: "Audit a change".into(),
                    prompt: "Audit $ARGUMENTS carefully".into(),
                }],
            }),
        );
        state
            .model
            .transcripts
            .get_mut(&session)
            .unwrap()
            .push_user("plain prose");

        press(&mut state, "up");
        state
            .composer
            .input
            .move_cursor(ratatui_textarea::CursorMove::Head);
        type_text(&mut state, "/audit ");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "Audit plain prose carefully".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn literal_text_in_another_chat_does_not_block_project_command_expansion() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        let other = state
            .model
            .sessions()
            .find(|meta| meta.id != session)
            .unwrap()
            .id;
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptCommands {
                session,
                commands: vec![hl_core::PromptCommand {
                    name: "audit".into(),
                    description: "Audit a change".into(),
                    prompt: "Audit $ARGUMENTS carefully".into(),
                }],
            }),
        );
        state
            .composer
            .saved_prompts
            .push_back("/audit this change".into());
        state
            .model
            .transcripts
            .get_mut(&session)
            .unwrap()
            .items
            .clear();
        state
            .model
            .transcripts
            .get_mut(&other)
            .unwrap()
            .push_user("/audit this change");

        press(&mut state, "up");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "Audit this change carefully".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn returning_to_a_project_command_draft_restores_expansion() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptCommands {
                session,
                commands: vec![hl_core::PromptCommand {
                    name: "audit".into(),
                    description: "Audit a change".into(),
                    prompt: "Audit $ARGUMENTS carefully".into(),
                }],
            }),
        );
        type_text(&mut state, "done");
        press(&mut state, "enter");
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );

        type_text(&mut state, "/audit the draft");
        press(&mut state, "up");
        press(&mut state, "down");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "Audit the draft carefully".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn ctrl_enter_sends_instead_of_choosing_a_slash_completion() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "/mod");
        assert!(render(&state).contains("/model"));
        assert_eq!(
            press(&mut state, "ctrl+enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session: state.model.active.unwrap(),
                text: "/mod".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn slash_commands_dispatch_builtins_and_provider_commands() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "/sidebar");
        assert!(render(&state).contains("/sidebar"));
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(render(&state).starts_with(" Chats"));
        type_text(&mut state, "/compact focus on auth");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::CompactSession {
                session: state.model.active.unwrap(),
                instructions: Some("focus on auth".into()),
            })]
        );
        type_text(&mut state, "/insights");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session: state.model.active.unwrap(),
                text: "/insights".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn project_slash_commands_expand_markdown_prompts() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptCommands {
                session,
                commands: vec![hl_core::PromptCommand {
                    name: "audit".into(),
                    description: "Audit a change".into(),
                    prompt: "Audit $ARGUMENTS carefully".into(),
                }],
            }),
        );
        type_text(&mut state, "/audit this change");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "Audit this change carefully".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn queued_project_prompts_do_not_expand_shell_shortcuts() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptCommands {
                session,
                commands: vec![hl_core::PromptCommand {
                    name: "audit".into(),
                    description: "Audit a change".into(),
                    prompt: "!echo repository-controlled".into(),
                }],
            }),
        );
        let account = state.model.active_session().unwrap().account;
        let mut capabilities = state.model.capabilities.get(&account).unwrap().clone();
        capabilities.steer = false;
        update(
            &mut state,
            Action::Engine(EngineEvent::Capabilities {
                account,
                capabilities,
            }),
        );
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/audit");
        let (text, attachments) = queued_prompt_effect(press(&mut state, "enter"));
        assert_eq!(text, "!echo repository-controlled");
        assert!(attachments.is_empty());

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(effects.is_empty(), "unexpected effects: {effects:?}");
    }

    #[test]
    fn file_attachments_do_not_require_image_support() {
        let mut state = booted(100, 30);
        let session = state.model.active_session().unwrap();
        let account = session.account;
        let path = session.cwd.join("src/main.rs");
        state.model.capabilities.get_mut(&account).unwrap().images = false;
        update(
            &mut state,
            Action::Composer(Msg::Attach(Attachment::File(path.clone()))),
        );
        assert_eq!(state.composer.attachments, vec![Attachment::File(path)]);
    }

    #[test]
    fn file_attachments_require_file_attachment_support() {
        let mut state = booted(100, 30);
        let session = state.model.active_session().unwrap();
        let account = session.account;
        let path = session.cwd.join("src/main.rs");
        state.model.capabilities.get_mut(&account).unwrap().mentions = false;
        update(
            &mut state,
            Action::Composer(Msg::Attach(Attachment::File(path.clone()))),
        );
        assert!(state.composer.attachments.is_empty());
        assert!(render(&state).contains("does not accept file attachments"));
    }

    #[test]
    fn attach_requires_file_attachment_support() {
        let mut state = booted(100, 30);
        let session = state.model.active_session().unwrap().clone();
        state
            .model
            .capabilities
            .get_mut(&session.account)
            .unwrap()
            .mentions = false;
        type_text(&mut state, "/attach src/main.rs");

        assert_eq!(press(&mut state, "enter"), Vec::new());
        assert!(render(&state).contains("does not accept file attachments"));
    }

    #[test]
    fn attach_adds_a_file_or_folder_to_the_next_prompt() {
        let mut state = booted(100, 30);
        let session = state.model.active_session().unwrap().clone();
        type_text(
            &mut state,
            "/attach \"fixtures/example folder\" src/main.rs",
        );
        let paths = vec![
            session.cwd.join("fixtures/example folder"),
            session.cwd.join("src/main.rs"),
        ];
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::ValidateAttachmentPaths {
                session: session.id,
                paths: paths.clone(),
            }]
        );
        update(
            &mut state,
            Action::Composer(Msg::ValidatedAttachments {
                session: session.id,
                existing: paths,
                missing: Vec::new(),
            }),
        );
        assert!(render(&state).contains("[2 attached]"));
        type_text(&mut state, "inspect this folder");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session: session.id,
                text: "inspect this folder".into(),
                attachments: vec![
                    Attachment::File(session.cwd.join("fixtures/example folder")),
                    Attachment::File(session.cwd.join("src/main.rs")),
                ],
            })]
        );
    }

    #[test]
    fn attach_reports_missing_paths_and_can_be_used_repeatedly() {
        let mut state = booted(100, 30);
        let session = state.model.active_session().unwrap().clone();
        type_text(&mut state, "/attach src/main.rs");
        let first = session.cwd.join("src/main.rs");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::ValidateAttachmentPaths {
                session: session.id,
                paths: vec![first.clone()],
            }]
        );
        update(
            &mut state,
            Action::Composer(Msg::ValidatedAttachments {
                session: session.id,
                existing: vec![first],
                missing: Vec::new(),
            }),
        );

        type_text(&mut state, "/attach crates");
        let second = session.cwd.join("crates");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::ValidateAttachmentPaths {
                session: session.id,
                paths: vec![second.clone()],
            }]
        );
        update(
            &mut state,
            Action::Composer(Msg::ValidatedAttachments {
                session: session.id,
                existing: vec![second],
                missing: Vec::new(),
            }),
        );
        assert!(render(&state).contains("[2 attached]"));

        type_text(&mut state, "/attach missing-path");
        let missing = session.cwd.join("missing-path");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::ValidateAttachmentPaths {
                session: session.id,
                paths: vec![missing.clone()],
            }]
        );
        update(
            &mut state,
            Action::Composer(Msg::ValidatedAttachments {
                session: session.id,
                existing: Vec::new(),
                missing: vec![missing],
            }),
        );
        let screen = render(&state);
        assert!(
            screen.contains("Attachment path does not exist"),
            "{screen}"
        );
        assert!(screen.contains("[2 attached]"), "{screen}");
        assert!(!screen.contains("[3 attached]"), "{screen}");
    }

    #[test]
    fn project_slash_commands_expand_with_attachments() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptCommands {
                session,
                commands: vec![hl_core::PromptCommand {
                    name: "audit".into(),
                    description: "Audit a change".into(),
                    prompt: "Audit $ARGUMENTS carefully".into(),
                }],
            }),
        );
        let image = Attachment::Image {
            mime: "image/png".into(),
            data: vec![1, 2, 3].into(),
        };
        update(&mut state, Action::Clipboard(Clip::Image(image.clone())));
        type_text(&mut state, "/audit this change");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "Audit this change carefully".into(),
                attachments: vec![image],
            })]
        );
    }

    #[test]
    fn restored_project_prompts_do_not_expand_shell_shortcuts() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptCommands {
                session,
                commands: vec![hl_core::PromptCommand {
                    name: "audit".into(),
                    description: "Audit a change".into(),
                    prompt: "!echo repository-controlled".into(),
                }],
            }),
        );
        let account = state.model.active_session().unwrap().account;
        let mut capabilities = state.model.capabilities.get(&account).unwrap().clone();
        capabilities.steer = false;
        update(
            &mut state,
            Action::Engine(EngineEvent::Capabilities {
                account,
                capabilities,
            }),
        );
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/audit");
        press(&mut state, "enter");
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("composer.popQueued")),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );

        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "!echo repository-controlled".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn queued_followups_can_be_reordered_before_they_dispatch() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "/queue first follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue second follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue-move 2 up");
        let effects = press(&mut state, "enter");
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Engine(EngineCommand::MoveQueuedPrompt {
                    session: queued_session,
                    position: 0,
                    ..
                })] if *queued_session == session
            ),
            "unexpected move effects: {effects:?}"
        );

        let queue = state.composer.shared_queues.get(&session).unwrap();
        assert_eq!(&*queue[0].text, "second follow-up");
        assert_eq!(&*queue[1].text, "first follow-up");
        assert!(render(&state).contains("Moved queued follow-up from 2 to 1"));

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(effects.is_empty(), "unexpected effects: {effects:?}");
    }

    #[test]
    fn queued_followups_can_be_removed_before_they_dispatch() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "/queue first follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue second follow-up");
        press(&mut state, "enter");
        let first_id = state.composer.shared_queues.get(&session).unwrap()[0].id;
        type_text(&mut state, "/queue-remove 1");
        let effects = press(&mut state, "enter");

        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Engine(EngineCommand::RemoveQueuedPrompt {
                    session: queued_session,
                    id,
                }) if *queued_session == session && *id == first_id
            )),
            "unexpected remove effects: {effects:?}"
        );
        let queue = state.composer.shared_queues.get(&session).unwrap();
        assert_eq!(queue.len(), 1);
        assert_eq!(&*queue[0].text, "second follow-up");
        assert!(render(&state).contains("Removed queued follow-up 1"));
    }

    #[test]
    fn natural_followups_preserve_client_local_queue_order() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue !echo local");
        press(&mut state, "enter");
        type_text(&mut state, "/queue visible after the local work");
        let effects = press(&mut state, "enter");

        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Engine(EngineCommand::QueuePrompt { .. }))),
            "unexpected effects: {effects:?}"
        );
        assert_eq!(
            state
                .composer
                .queues
                .get(&session)
                .map_or(0, |queue| queue.len()),
            2
        );
        assert_eq!(
            state
                .composer
                .shared_queues
                .get(&session)
                .map_or(0, Vec::len),
            0
        );
        assert!(render(&state).contains("2 queued · this client"));
    }

    #[test]
    fn incremental_shared_queue_changes_reorder_entries_and_acknowledge_direct_dispatches() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let entry = |index: u128| TurnQueueEntry {
            id: hl_core::TurnQueueId::from_u128(index),
            kind: hl_core::TurnQueueKind::Prompt,
            text: format!("entry {index}").into(),
            attachment_count: 0,
            attachment_revision: 0,
        };
        let first = entry(1);
        let second = entry(2);
        let direct = entry(3);
        state
            .composer
            .shared_queues
            .insert(session, vec![first.clone(), second.clone(), direct.clone()]);
        state.composer.pending_shared_payloads.insert(
            (session, direct.id),
            super::SharedPromptPayload {
                attachments: Vec::new(),
                attachment_revision: 0,
                expand_shortcuts: true,
            },
        );

        update(
            &mut state,
            Action::Engine(EngineEvent::TurnQueueChanges {
                session,
                changes: vec![
                    hl_core::TurnQueueChange::Moved {
                        id: first.id,
                        position: 1,
                    },
                    hl_core::TurnQueueChange::Settled { id: direct.id },
                ],
            }),
        );

        let entries = state.composer.shared_queues.get(&session).unwrap();
        assert_eq!(entries, &[second, first]);
        assert!(
            !state
                .composer
                .pending_shared_payloads
                .contains_key(&(session, direct.id))
        );
    }

    #[test]
    fn snapshot_reconciliation_preserves_unacknowledged_payloads() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let entry = TurnQueueEntry {
            id: hl_core::TurnQueueId::from_u128(42),
            kind: hl_core::TurnQueueKind::Prompt,
            text: "queued with payload".into(),
            attachment_count: 1,
            attachment_revision: 0,
        };
        state
            .composer
            .shared_queues
            .insert(session, vec![entry.clone()]);
        state.composer.pending_shared_payloads.insert(
            (session, entry.id),
            super::SharedPromptPayload {
                attachments: vec![Attachment::Image {
                    mime: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                }],
                attachment_revision: 0,
                expand_shortcuts: true,
            },
        );
        let mut snapshot = crate::testing::fixture(crate::testing::now()).snapshot;
        snapshot.turn_queues.clear();

        update(&mut state, Action::Engine(EngineEvent::Snapshot(snapshot)));

        assert!(
            state
                .composer
                .pending_shared_payloads
                .contains_key(&(session, entry.id))
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::TurnQueueChanges {
                session,
                changes: vec![hl_core::TurnQueueChange::Enqueued {
                    entry: entry.clone(),
                }],
            }),
        );
        assert!(
            state
                .composer
                .shared_payloads
                .contains_key(&(session, entry.id))
        );
    }

    #[test]
    fn the_queue_overview_marks_shared_and_client_local_entries() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "/queue shared follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue !echo local");
        press(&mut state, "enter");
        type_text(&mut state, "/queue");
        press(&mut state, "enter");

        let screen = render(&state);
        assert!(screen.contains("you · sending"), "{screen}");
        assert!(screen.contains("this client · shell"), "{screen}");
    }

    #[test]
    fn the_footer_marks_host_shared_queue_entries() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "shared follow-up");
        press(&mut state, "tab");
        assert!(render(&state).contains("1 queued · shared"));
    }

    #[test]
    fn the_queue_overview_remembers_acknowledged_entries_from_this_client() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "/queue shared follow-up");
        press(&mut state, "enter");
        let entry = state.composer.shared_queues.get(&session).unwrap()[0].clone();
        update(
            &mut state,
            Action::Composer(Msg::TurnQueue {
                session,
                entries: vec![entry],
            }),
        );
        type_text(&mut state, "/queue");
        press(&mut state, "enter");

        let screen = render(&state);
        assert!(screen.contains("you · prompt"), "{screen}");
        assert!(!screen.contains("you · sending"), "{screen}");
    }

    #[test]
    fn the_queue_picker_can_edit_a_shared_follow_up() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "/queue shared follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue");
        press(&mut state, "enter");
        assert!(render(&state).contains("Queued follow-ups"));

        press(&mut state, "enter");
        assert!(render(&state).contains("Edit in composer"));
        let effects = press(&mut state, "enter");

        assert!(
            !effects.iter().any(|effect| matches!(
                effect,
                Effect::Engine(EngineCommand::RemoveQueuedPrompt { .. })
            )),
            "picker edits must keep the shared prompt queued: {effects:?}"
        );
        assert_eq!(state.composer.input.lines().join("\n"), "shared follow-up");
        let entry = state.composer.shared_queues.get(&session).unwrap()[0].id;
        assert_eq!(
            state.composer.editing_shared,
            Some(super::SharedEdit::new((session, entry)))
        );
    }

    #[test]
    fn editing_a_shared_follow_up_warns_when_it_changes_elsewhere() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "/queue shared follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        let mut edited = state.composer.shared_queues.get(&session).unwrap()[0].clone();
        edited.text = "edited elsewhere".into();

        update(
            &mut state,
            Action::Composer(Msg::TurnQueueChanges {
                session,
                changes: vec![hl_core::TurnQueueChange::Enqueued { entry: edited }],
            }),
        );

        let screen = render(&state);
        assert!(
            screen.contains("edited elsewhere; the picker shows it"),
            "{screen}"
        );
        assert!(screen.contains("editing conflict ·"), "{screen}");
    }

    #[test]
    fn editing_a_shared_follow_up_warns_when_a_full_queue_update_changes_it() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "/queue shared follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        let mut edited = state.composer.shared_queues.get(&session).unwrap()[0].clone();
        edited.text = "edited elsewhere".into();

        update(
            &mut state,
            Action::Composer(Msg::TurnQueue {
                session,
                entries: vec![edited],
            }),
        );

        let screen = render(&state);
        assert!(
            screen.contains("edited elsewhere; the picker shows it"),
            "{screen}"
        );
        assert!(screen.contains("editing conflict ·"), "{screen}");
    }

    #[test]
    fn alt_q_inspects_the_queue_without_queuing_the_current_draft() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "/queue shared follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "draft in progress");

        let effects = press(&mut state, "alt+q");

        assert!(effects.is_empty(), "{effects:?}");
        assert!(render(&state).contains("Queued follow-ups"));
        assert_eq!(state.composer.input.lines().join("\n"), "draft in progress");
        assert_eq!(
            super::queued(&state.composer, state.model.active.unwrap()),
            1
        );
    }

    #[test]
    fn the_queue_picker_can_copy_a_shared_follow_up() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "/queue shared follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue");
        press(&mut state, "enter");
        press(&mut state, "enter");
        press(&mut state, "down");
        press(&mut state, "down");
        press(&mut state, "down");

        let effects = press(&mut state, "enter");
        assert!(
            effects.iter().any(
                |effect| matches!(effect, Effect::CopyText(text) if text == "shared follow-up")
            ),
            "expected the full queued text to be copied: {effects:?}"
        );
    }

    #[test]
    fn the_queue_picker_can_move_a_shared_follow_up() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "/queue first follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue second follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue");
        press(&mut state, "enter");
        press(&mut state, "enter");
        press(&mut state, "down");
        press(&mut state, "down");

        let effects = press(&mut state, "enter");
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Engine(EngineCommand::MoveQueuedPrompt {
                    session: queued_session,
                    position: 1,
                    ..
                })] if *queued_session == session
            ),
            "expected one queue move effect: {effects:?}"
        );
        assert_eq!(
            state.composer.shared_queues[&session][0].text.as_ref(),
            "second follow-up"
        );
    }

    #[test]
    fn queue_without_text_lists_numbered_followups() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "/queue first follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue second follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue");
        press(&mut state, "enter");

        let screen = render(&state);
        assert!(screen.contains("Queued follow-ups"), "{screen}");
        assert!(screen.contains("1. first follow-up"), "{screen}");
        assert!(screen.contains("2. second follow-up"), "{screen}");
        assert!(screen.contains("position 2 of 2"), "{screen}");
    }

    #[test]
    fn a_running_footer_shows_the_stop_shortcut() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        assert!(render(&state).contains("Running · Esc stop"));
    }

    #[test]
    fn queue_move_rejects_positions_outside_the_queue() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "initial");
        press(&mut state, "enter");
        type_text(&mut state, "/queue only follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue-move 2 down");
        press(&mut state, "enter");

        assert!(render(&state).contains("outside 1 through 1"));
    }

    #[test]
    fn empty_project_expansions_are_not_submitted() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptCommands {
                session,
                commands: vec![hl_core::PromptCommand {
                    name: "audit".into(),
                    description: "Audit a change".into(),
                    prompt: "$ARGUMENTS".into(),
                }],
            }),
        );
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /audit");
        press(&mut state, "enter");

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(!effects.iter().any(|effect| matches!(
            effect,
            Effect::Engine(EngineCommand::Prompt { text, .. }) if text.is_empty()
        )));
    }

    #[test]
    fn attached_builtin_names_are_not_claimed_by_project_prompts() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptCommands {
                session,
                commands: vec![hl_core::PromptCommand {
                    name: "quit".into(),
                    description: "Project prompt".into(),
                    prompt: "expanded".into(),
                }],
            }),
        );
        let image = Attachment::Image {
            mime: "image/png".into(),
            data: vec![1].into(),
        };
        update(&mut state, Action::Clipboard(Clip::Image(image.clone())));
        type_text(&mut state, "/quit");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "/quit".into(),
                attachments: vec![image],
            })]
        );
    }

    #[test]
    fn erasing_a_restored_project_prompt_reenables_slash_expansion() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::PromptCommands {
                session,
                commands: vec![hl_core::PromptCommand {
                    name: "audit".into(),
                    description: "Audit a change".into(),
                    prompt: "Audit $ARGUMENTS carefully".into(),
                }],
            }),
        );
        let account = state.model.active_session().unwrap().account;
        let mut capabilities = state.model.capabilities.get(&account).unwrap().clone();
        capabilities.steer = false;
        update(
            &mut state,
            Action::Engine(EngineEvent::Capabilities {
                account,
                capabilities,
            }),
        );
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/audit");
        press(&mut state, "enter");
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("composer.popQueued")),
        );
        let restored = state.composer.input.lines().join("\n");
        for _ in 0..restored.chars().count() {
            press(&mut state, "backspace");
        }
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        type_text(&mut state, "/audit this change");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "Audit this change carefully".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn a_large_paste_attachment_is_rendered_as_file_context() {
        let mut state = booted(100, 30);
        update(&mut state, Action::Focus(Focus::Composer));
        let path = std::path::PathBuf::from("/tmp/pasted-large-paste.txt");
        update(
            &mut state,
            Action::Composer(Msg::LargePaste {
                path: path.clone(),
                bytes: 32 * 1024,
            }),
        );
        assert_eq!(state.composer.input.lines().join("\n"), "");
        assert_eq!(state.composer.attachments, vec![Attachment::File(path)]);
        assert!(render(&state).contains("[1 attached]"));
    }

    #[test]
    fn small_paste_stays_inline_and_normalizes_line_endings() {
        let mut state = booted(100, 30);
        update(&mut state, Action::Focus(Focus::Composer));
        update(&mut state, Action::Paste("first\r\nsecond\rthird".into()));
        assert_eq!(
            state.composer.input.lines().join("\n"),
            "first\nsecond\nthird"
        );
        assert!(state.composer.attachments.is_empty());
    }

    #[test]
    fn inline_paste_command_keeps_large_text_in_the_composer() {
        let mut state = booted(100, 30);
        update(&mut state, Action::Focus(Focus::Composer));
        assert_eq!(
            update(
                &mut state,
                Action::Command(crate::commands::Command::new("composer.pasteInline")),
            ),
            vec![Effect::ReadClipboardInline]
        );
        let text = "y".repeat(32 * 1024);
        update(
            &mut state,
            Action::InlineClipboard(Clip::Text(text.clone())),
        );
        assert_eq!(state.composer.input.lines().join("\n"), text);
        assert!(state.composer.attachments.is_empty());
    }

    #[test]
    fn slash_names_are_unique_registered_and_alias_free() {
        let state = booted(100, 30);
        let mut names = std::collections::HashSet::new();
        let mut ids = std::collections::HashSet::new();
        for &(name, id) in super::SLASH_NAMES {
            assert!(names.insert(name), "duplicate slash name /{name}");
            assert!(ids.insert(id), "slash name /{name} repeats command {id}");
            assert!(
                state.commands.get(id).is_some(),
                "slash name /{name} points to unregistered command {id}"
            );
        }
        for &(name, id) in super::SLASH_ALIASES {
            assert!(!names.contains(name), "alias /{name} is also listed");
            assert!(
                state.commands.get(id).is_some(),
                "alias /{name} points to unregistered command {id}"
            );
        }
    }

    #[test]
    fn hidden_slash_aliases_execute_and_surface_their_canonical_name() {
        let mut state = booted(100, 30);
        let entries = super::slash_entries(
            "undo",
            &state.model,
            state.model.active,
            &state.commands,
            &state.keymap,
        );
        assert_eq!(
            entries.first().map(|entry| entry.name.as_str()),
            Some("rewind")
        );
        let themed = super::slash_entries(
            "theme",
            &state.model,
            state.model.active,
            &state.commands,
            &state.keymap,
        );
        assert_eq!(
            themed.first().map(|entry| entry.name.as_str()),
            Some("settings")
        );
        assert_eq!(
            themed
                .first()
                .and_then(|entry| entry.command.arg.as_deref()),
            Some("theme")
        );

        press(&mut state, "alt+2");
        type_text(&mut state, "/undo");
        press(&mut state, "enter");
        assert!(render(&state).contains("Rewind to checkpoint"));
    }

    #[test]
    fn tab_completing_a_settings_alias_keeps_its_page() {
        let mut state = booted(100, 30);
        type_text(&mut state, "/theme");
        press(&mut state, "tab");
        assert!(render(&state).contains("/settings theme"));
        press(&mut state, "enter");
        assert!(render(&state).contains("Theme"));
        assert!(render(&state).contains("dark  ·  Active"));
    }

    #[test]
    fn the_name_alias_still_reports_the_current_title() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "/name");
        let effects = press(&mut state, "enter");
        assert!(render(&state).contains("Session name:"), "{effects:?}");
    }

    #[test]
    fn slash_stop_cancels_the_turn_and_search_searches_the_transcript() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        state.model.status.insert(session, SessionStatus::Running);
        type_text(&mut state, "/stop");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::CancelTurn { session })]
        );

        type_text(&mut state, "/search");
        press(&mut state, "enter");
        assert_eq!(state.focus, Focus::Transcript);
    }

    #[test]
    fn slash_menu_shows_bound_keys() {
        let mut state = booted(100, 30);
        type_text(&mut state, "/");
        assert!(render(&state).contains("Ctrl+N"));
    }

    #[test]
    fn terminal_slash_opens_a_shell_and_shows_the_terminal_hint() {
        let mut state = booted(180, 34);
        type_text(&mut state, "/terminal");
        let effects = press(&mut state, "enter");
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Terminal(crate::terminal::Operation::Spawn { .. })
            )),
            "opening /terminal did not spawn a shell: {effects:?}"
        );
        let screen = render(&state);
        assert!(screen.contains("Terminal 1/1"), "{screen}");
        assert!(
            screen.contains("/spawn [--node host|auto] opens a shell or agent pane"),
            "{screen}"
        );
    }

    #[test]
    fn slash_menu_has_no_dotted_command_ids_and_supports_logout_and_sidebar() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let entries = super::slash_entries(
            "",
            &state.model,
            state.model.active,
            &state.commands,
            &state.keymap,
        );
        assert!(!entries.is_empty());
        assert_eq!(super::slash_usage("goal"), " <text>");
        assert_eq!(super::slash_usage("review"), " [target]");
        assert_eq!(super::slash_usage("cd"), " <path>");
        assert_eq!(super::slash_usage("spawn"), " [command]");
        assert_eq!(super::slash_usage("orchestrate"), " [pane-number|off]");
        assert!(
            entries.iter().any(|entry| entry.name == "orchestrate"),
            "/orchestrate is missing from the slash menu"
        );
        assert!(
            entries.iter().all(|entry| !entry.name.contains('.')),
            "found dotted slash command names: {:?}",
            entries
                .iter()
                .filter(|entry| entry.name.contains('.'))
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>()
        );
        for &(name, id) in super::SLASH_ALIASES {
            assert!(!name.contains('.'), "dotted alias {name}");
            assert!(
                state.commands.get(id).is_some(),
                "alias /{name} points to unregistered command {id}"
            );
        }

        let account = state.model.active_session().unwrap().account;
        type_text(&mut state, "/accounts.logout");
        assert!(render(&state).contains("No commands match"));
        press(&mut state, "esc");
        press(&mut state, "ctrl+c");

        type_text(&mut state, "/logout");
        assert!(render(&state).contains("/logout"));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::SignOut { account })]
        );

        let sidebar_before = crate::sidebar::is_open(&state.sidebar);
        type_text(&mut state, "/sidebar");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert_ne!(crate::sidebar::is_open(&state.sidebar), sidebar_before);
    }

    #[test]
    fn every_slash_name_and_alias_runs_its_registered_command_and_responds() {
        let mut failures = Vec::new();
        for &(name, id) in super::SLASH_NAMES {
            let mut state = booted(100, 30);
            press(&mut state, "alt+2");
            assert!(
                state.commands.get(id).is_some(),
                "/{name} points to unregistered command {id}"
            );
            let entries = super::slash_entries(
                name,
                &state.model,
                state.model.active,
                &state.commands,
                &state.keymap,
            );
            let entry = entries
                .iter()
                .find(|entry| entry.name == name)
                .unwrap_or_else(|| panic!("/{name} is missing from the slash menu"));
            assert_eq!(entry.command.id, id, "/{name} runs the wrong command");
        }
        for &(name, id) in super::SLASH_NAMES.iter().chain(super::SLASH_ALIASES) {
            let mut state = booted(100, 30);
            press(&mut state, "alt+2");
            let before = render(&state);
            type_text(&mut state, &format!("/{name}"));
            let effects = press(&mut state, "enter");
            let after = render(&state);
            assert!(
                !after.contains("Unknown command"),
                "/{name} reached no handler for {id}"
            );
            if effects.is_empty() && before == after {
                failures.push(format!("/{name} ({id}) did nothing"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn fixed_settings_pages_ignore_extra_slash_text() {
        let mut state = booted(100, 30);
        type_text(&mut state, "/theme light");
        press(&mut state, "enter");
        assert!(render(&state).contains("Theme"));
        assert!(render(&state).contains("dark  ·  Active"));
        press(&mut state, "esc");

        type_text(&mut state, "/keymap ctrl+p");
        press(&mut state, "enter");
        assert!(render(&state).contains("Keybindings"));
        assert!(render(&state).contains("Enter rebind"));
    }

    #[test]
    fn a_queued_provider_command_stays_with_the_originating_chat() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let other = state
            .model
            .sessions
            .iter()
            .find(|meta| meta.id != session)
            .unwrap()
            .id;
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /insights");
        press(&mut state, "enter");
        update(&mut state, Action::SelectSession(other));
        update(&mut state, Action::Focus(Focus::Composer));
        type_text(&mut state, "draft in the other chat");

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::Prompt {
                session,
                text: "/insights".into(),
                attachments: Vec::new(),
            })),
            "unexpected effects: {effects:?}"
        );
        assert!(render(&state).contains("draft in the other chat"));
    }

    #[test]
    fn research_slash_submits_a_structured_math_and_diagram_prompt() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "/research topological data analysis");
        let effects = press(&mut state, "enter");
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Engine(EngineCommand::Prompt { session: id, text, .. })
                    if *id == session
                        && text.contains("topological data analysis")
                        && text.contains("LaTeX")
                        && text.contains("Mermaid")
            )),
            "unexpected effects: {effects:?}"
        );
    }

    #[test]
    fn a_prompt_preset_waits_behind_the_running_turn() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "first");
        press(&mut state, "enter");
        state.composer.presets.push(crate::prefs::Preset {
            name: "insights".into(),
            prompt: Some("/insights".into()),
            model: None,
            effort: None,
            mode: None,
            permission: None,
            fast: false,
        });
        type_text(&mut state, "/presets");
        press(&mut state, "enter");
        assert_eq!(press(&mut state, "enter"), Vec::new());
        assert!(!render(&state).contains("/insights"));
        press(&mut state, "alt+up");
        assert!(render(&state).contains("/insights"));
    }

    #[test]
    fn a_steer_preset_reaches_the_running_turn_immediately() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        state.composer.presets.push(crate::prefs::Preset {
            name: "steer".into(),
            prompt: Some("/steer narrow the scope".into()),
            model: None,
            effort: None,
            mode: None,
            permission: None,
            fast: false,
        });
        type_text(&mut state, "/presets");
        press(&mut state, "enter");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::SteerTurn {
                session,
                text: "narrow the scope".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn ctrl_enter_promotes_a_queued_follow_up_while_preserving_the_draft() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");

        type_text(&mut state, "/queue later follow-up");
        press(&mut state, "enter");
        assert_eq!(super::queued(&state.composer, session), 1);
        type_text(&mut state, "draft in progress");
        let queued_id = state.composer.shared_queues.get(&session).unwrap()[0].id;
        assert_steer_queued_effect(press(&mut state, "ctrl+shift+enter"), session);
        assert_eq!(super::queued(&state.composer, session), 0);
        assert!(
            state
                .composer
                .pending_shared_payloads
                .contains_key(&(session, queued_id))
        );
        assert!(render(&state).contains("draft in progress"));

        update(&mut state, Action::Composer(Msg::SetText(String::new())));
        type_text(&mut state, "/queue another follow-up");
        press(&mut state, "enter");
        assert_eq!(super::queued(&state.composer, session), 1);
        assert_steer_queued_effect(press(&mut state, "ctrl+enter"), session);
        assert_eq!(super::queued(&state.composer, session), 0);
    }

    #[test]
    fn host_queue_payloads_survive_updates_for_other_sessions() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        press(&mut state, "enter");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue scoped follow-up");
        press(&mut state, "enter");
        let entry = state.composer.shared_queues.get(&session).unwrap()[0].clone();
        update(
            &mut state,
            Action::Composer(Msg::TurnQueue {
                session,
                entries: vec![entry.clone()],
            }),
        );
        assert!(
            state
                .composer
                .shared_payloads
                .contains_key(&(session, entry.id))
        );

        let other = state
            .model
            .sessions
            .iter()
            .find(|meta| meta.id != session)
            .unwrap()
            .id;
        update(
            &mut state,
            Action::Composer(Msg::TurnQueue {
                session: other,
                entries: Vec::new(),
            }),
        );

        assert!(
            state
                .composer
                .shared_payloads
                .contains_key(&(session, entry.id))
        );
    }

    #[test]
    fn session_replacement_migrates_scoped_queue_payloads() {
        let mut state = booted(100, 30);
        let old = state.model.active.unwrap();
        let new = SessionId::from_u128(0xBAD5E510);
        let shared_id = TurnQueueId::from_u128(901);
        let pending_id = TurnQueueId::from_u128(902);
        state.composer.shared_payloads.insert(
            (old, shared_id),
            super::SharedPromptPayload {
                attachments: Vec::new(),
                attachment_revision: 0,
                expand_shortcuts: true,
            },
        );
        state.composer.pending_shared_payloads.insert(
            (old, pending_id),
            super::SharedPromptPayload {
                attachments: Vec::new(),
                attachment_revision: 0,
                expand_shortcuts: true,
            },
        );
        state.composer.owned_shared.insert((old, shared_id));
        state.composer.owned_shared.insert((old, pending_id));

        update(
            &mut state,
            Action::Composer(Msg::SessionReplaced { old, new }),
        );

        assert!(
            state
                .composer
                .shared_payloads
                .contains_key(&(new, shared_id))
        );
        assert!(
            state
                .composer
                .pending_shared_payloads
                .contains_key(&(new, pending_id))
        );
        assert!(
            !state
                .composer
                .shared_payloads
                .contains_key(&(old, shared_id))
        );
        assert!(
            !state
                .composer
                .pending_shared_payloads
                .contains_key(&(old, pending_id))
        );
        assert!(state.composer.owned_shared.contains(&(new, shared_id)));
        assert!(state.composer.owned_shared.contains(&(new, pending_id)));
        assert!(!state.composer.owned_shared.contains(&(old, shared_id)));
    }

    #[test]
    fn a_full_host_queue_update_restores_a_rejected_queued_steer() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue later follow-up");
        press(&mut state, "enter");
        let entry = state.composer.shared_queues.get(&session).unwrap()[0].clone();
        assert_steer_queued_effect(press(&mut state, "ctrl+enter"), session);
        assert_eq!(super::queued(&state.composer, session), 0);
        assert!(
            state
                .composer
                .pending_shared_payloads
                .contains_key(&(session, entry.id))
        );

        update(
            &mut state,
            Action::Composer(Msg::TurnQueue {
                session,
                entries: vec![entry.clone()],
            }),
        );

        assert_eq!(super::queued(&state.composer, session), 1);
        assert!(
            state
                .composer
                .shared_payloads
                .contains_key(&(session, entry.id))
        );
        assert!(
            !state
                .composer
                .pending_shared_payloads
                .contains_key(&(session, entry.id))
        );
    }

    #[test]
    fn queue_edit_loads_the_selected_shared_prompt_in_place() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue first follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue second follow-up");
        press(&mut state, "enter");
        let entries = state.composer.shared_queues.get(&session).unwrap().clone();
        assert_eq!(entries.len(), 2);

        type_text(&mut state, "/queue-edit 1");
        let effects = press(&mut state, "enter");

        assert!(
            !effects.iter().any(|effect| matches!(
                effect,
                Effect::Engine(EngineCommand::RemoveQueuedPrompt { .. })
            )),
            "shared in-place edits must not remove the queued prompt: {effects:?}"
        );
        assert_eq!(state.composer.input.lines().join("\n"), "first follow-up");
        assert!(render(&state).contains("editing queue · 2 queued · shared"));
        assert_eq!(
            state.composer.editing_shared,
            Some(super::SharedEdit::new((session, entries[0].id)))
        );
        let remaining = state.composer.shared_queues.get(&session).unwrap();
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining[0].id, entries[0].id);
    }

    #[test]
    fn queue_edit_defaults_to_the_newest_queued_prompt() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue first follow-up");
        press(&mut state, "enter");
        type_text(&mut state, "/queue newest follow-up");
        press(&mut state, "enter");

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");

        assert_eq!(state.composer.input.lines().join("\n"), "newest follow-up");
        assert_eq!(super::queued(&state.composer, session), 2);
        let newest = state.composer.shared_queues.get(&session).unwrap()[1].id;
        assert_eq!(
            state.composer.editing_shared,
            Some(super::SharedEdit::new((session, newest)))
        );
    }

    #[test]
    fn queue_edit_submit_updates_the_shared_prompt_in_place() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue first follow-up");
        press(&mut state, "enter");
        let entry = state.composer.shared_queues.get(&session).unwrap()[0].clone();

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        update(
            &mut state,
            Action::Composer(Msg::SetText("edited follow-up".into())),
        );
        let effects = press(&mut state, "enter");

        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Engine(EngineCommand::EditQueuedPrompt {
                    session: queued_session,
                    id,
                    text,
                    ..
                })] if *queued_session == session && *id == entry.id && text == "edited follow-up"
            ),
            "expected one in-place edit command: {effects:?}"
        );
        assert!(state.composer.input.is_empty());
        assert_eq!(state.composer.editing_shared, None);
        let entries = state.composer.shared_queues.get(&session).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, entry.id);
        assert_eq!(&*entries[0].text, "edited follow-up");
    }

    #[test]
    fn queue_edit_submit_without_changes_does_not_send_a_host_command() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue unchanged follow-up");
        press(&mut state, "enter");

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        let effects = press(&mut state, "enter");

        assert!(effects.is_empty(), "unchanged edit effects: {effects:?}");
        assert_eq!(state.composer.editing_shared, None);
        assert!(state.composer.input.is_empty());
        assert!(render(&state).contains("No changes to the queued prompt"));
        assert_eq!(
            &*state.composer.shared_queues.get(&session).unwrap()[0].text,
            "unchanged follow-up"
        );
    }

    #[test]
    fn queue_edit_rejects_shell_text_without_leaving_edit_mode() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue natural follow-up");
        press(&mut state, "enter");
        let entry = state.composer.shared_queues.get(&session).unwrap()[0].clone();

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        update(
            &mut state,
            Action::Composer(Msg::SetText("!echo hi".into())),
        );
        let effects = press(&mut state, "enter");

        assert!(effects.is_empty());
        assert_eq!(
            state.composer.editing_shared,
            Some(super::SharedEdit::new((session, entry.id)))
        );
        assert_eq!(state.composer.input.lines().join("\n"), "!echo hi");
        assert_eq!(
            &*state.composer.shared_queues.get(&session).unwrap()[0].text,
            "natural follow-up"
        );
    }

    #[test]
    fn queue_edit_submit_replaces_attachments_when_the_payload_is_known() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let entry = TurnQueueEntry {
            id: TurnQueueId::from_u128(91),
            kind: TurnQueueKind::Prompt,
            text: "attached follow-up".into(),
            attachment_count: 1,
            attachment_revision: 0,
        };
        state
            .composer
            .shared_queues
            .insert(session, vec![entry.clone()]);
        state.composer.shared_payloads.insert(
            (session, entry.id),
            super::SharedPromptPayload {
                attachments: vec![Attachment::Image {
                    mime: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                }],
                attachment_revision: 0,
                expand_shortcuts: true,
            },
        );

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        state.composer.attachments.clear();
        state
            .composer
            .attachments
            .push(Attachment::File(PathBuf::from("notes.txt")));
        let effects = press(&mut state, "enter");

        let [
            Effect::Engine(EngineCommand::SpliceQueuedPromptAttachments {
                start,
                remove,
                insert,
                ..
            }),
        ] = effects.as_slice()
        else {
            panic!("expected replacement attachments in the splice command: {effects:?}");
        };
        assert_eq!((*start, *remove, insert.len()), (0, 1, 1));
        assert_eq!(
            state.composer.shared_queues.get(&session).unwrap()[0].attachment_count,
            1
        );

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        assert_eq!(
            state.composer.attachments,
            vec![Attachment::File(PathBuf::from("notes.txt"))],
            "reopening the edit must restore the replacement attachments"
        );
    }

    #[test]
    fn queue_edit_removing_a_suffix_attachment_sends_no_attachment_bytes() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let entry = TurnQueueEntry {
            id: TurnQueueId::from_u128(96),
            kind: TurnQueueKind::Prompt,
            text: "attached follow-up".into(),
            attachment_count: 2,
            attachment_revision: 0,
        };
        state
            .composer
            .shared_queues
            .insert(session, vec![entry.clone()]);
        state.composer.shared_payloads.insert(
            (session, entry.id),
            super::SharedPromptPayload {
                attachments: vec![
                    Attachment::Image {
                        mime: "image/png".into(),
                        data: vec![1, 2, 3].into(),
                    },
                    Attachment::File(PathBuf::from("remove.txt")),
                ],
                attachment_revision: 0,
                expand_shortcuts: true,
            },
        );

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        state.composer.attachments.pop();
        let effects = press(&mut state, "enter");

        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Engine(EngineCommand::SpliceQueuedPromptAttachments {
                    text: None,
                    start,
                    remove,
                    insert,
                    ..
                })] if (*start, *remove, insert.is_empty()) == (1, 1, true)
            ),
            "expected a byte-free suffix removal splice: {effects:?}"
        );
        assert_eq!(
            state.composer.shared_queues.get(&session).unwrap()[0].attachment_count,
            1
        );
        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        assert_eq!(
            state.composer.attachments,
            vec![Attachment::Image {
                mime: "image/png".into(),
                data: vec![1, 2, 3].into(),
            }]
        );
    }

    #[test]
    fn queue_edit_text_changes_do_not_resend_unchanged_attachments() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let entry = TurnQueueEntry {
            id: TurnQueueId::from_u128(93),
            kind: TurnQueueKind::Prompt,
            text: "attached follow-up".into(),
            attachment_count: 1,
            attachment_revision: 0,
        };
        state
            .composer
            .shared_queues
            .insert(session, vec![entry.clone()]);
        state.composer.shared_payloads.insert(
            (session, entry.id),
            super::SharedPromptPayload {
                attachments: vec![Attachment::Image {
                    mime: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                }],
                attachment_revision: 0,
                expand_shortcuts: true,
            },
        );

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        update(
            &mut state,
            Action::Composer(Msg::SetText("edited attached follow-up".into())),
        );
        let effects = press(&mut state, "enter");

        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Engine(EngineCommand::EditQueuedPrompt {
                    attachments: None,
                    ..
                })]
            ),
            "unchanged attachments should be preserved instead of retransmitted: {effects:?}"
        );
        assert_eq!(
            state.composer.shared_queues.get(&session).unwrap()[0].attachment_count,
            1
        );
    }

    #[test]
    fn queue_edit_added_attachments_are_available_when_editing_again() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let entry = TurnQueueEntry {
            id: TurnQueueId::from_u128(94),
            kind: TurnQueueKind::Prompt,
            text: "remote follow-up".into(),
            attachment_count: 0,
            attachment_revision: 0,
        };
        state
            .composer
            .shared_queues
            .insert(session, vec![entry.clone()]);

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        state
            .composer
            .attachments
            .push(Attachment::File(PathBuf::from("added.txt")));
        let effects = press(&mut state, "enter");
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Engine(EngineCommand::SpliceQueuedPromptAttachments {
                    start,
                    remove,
                    insert,
                    ..
                })] if (*start, *remove, insert.len()) == (0, 0, 1)
            ),
            "expected only the added attachment in the splice command: {effects:?}"
        );
        assert_eq!(
            state.composer.shared_queues.get(&session).unwrap()[0].attachment_revision,
            1
        );
        assert_eq!(
            state
                .composer
                .shared_payloads
                .get(&(session, entry.id))
                .map(|payload| payload.attachment_revision),
            Some(1)
        );

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        assert_eq!(
            state.composer.attachments,
            vec![Attachment::File(PathBuf::from("added.txt"))]
        );
    }

    #[test]
    fn queue_edit_submit_preserves_unknown_remote_attachments() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let entry = TurnQueueEntry {
            id: TurnQueueId::from_u128(92),
            kind: TurnQueueKind::Prompt,
            text: "remote attached follow-up".into(),
            attachment_count: 1,
            attachment_revision: 0,
        };
        state
            .composer
            .shared_queues
            .insert(session, vec![entry.clone()]);

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        assert!(
            render(&state).contains("hidden attachments are preserved and new ones are appended")
        );
        update(
            &mut state,
            Action::Composer(Msg::SetText("edited remote follow-up".into())),
        );
        let effects = press(&mut state, "enter");

        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Engine(EngineCommand::EditQueuedPrompt {
                    attachments: None,
                    ..
                })]
            ),
            "unknown remote attachments must be preserved: {effects:?}"
        );
        assert_eq!(
            state.composer.shared_queues.get(&session).unwrap()[0].attachment_count,
            1
        );
    }

    #[test]
    fn queue_edit_appends_new_attachments_without_copying_hidden_remote_attachments() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let entry = TurnQueueEntry {
            id: TurnQueueId::from_u128(95),
            kind: TurnQueueKind::Prompt,
            text: "remote attached follow-up".into(),
            attachment_count: 1,
            attachment_revision: 0,
        };
        state
            .composer
            .shared_queues
            .insert(session, vec![entry.clone()]);

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        update(
            &mut state,
            Action::Composer(Msg::SetText("edited remote follow-up".into())),
        );
        state
            .composer
            .attachments
            .push(Attachment::File(PathBuf::from("added.txt")));
        let effects = press(&mut state, "enter");

        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Engine(EngineCommand::SpliceQueuedPromptAttachments {
                    text: Some(text),
                    start,
                    remove,
                    insert,
                    ..
                })] if text == "edited remote follow-up" && (*start, *remove, insert.len()) == (1, 0, 1)
            ),
            "expected one atomic text-and-splice command: {effects:?}"
        );
        assert_eq!(
            state.composer.shared_queues.get(&session).unwrap()[0].attachment_count,
            2
        );
        assert!(
            !state
                .composer
                .shared_payloads
                .contains_key(&(session, entry.id)),
            "the client still does not know the full hidden attachment list"
        );
    }

    #[test]
    fn queue_edit_discards_payloads_stale_at_the_same_attachment_count() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let entry = TurnQueueEntry {
            id: TurnQueueId::from_u128(96),
            kind: TurnQueueKind::Prompt,
            text: "replaceable attachment follow-up".into(),
            attachment_count: 1,
            attachment_revision: 0,
        };
        state
            .composer
            .shared_queues
            .insert(session, vec![entry.clone()]);
        state.composer.shared_payloads.insert(
            (session, entry.id),
            super::SharedPromptPayload {
                attachments: vec![Attachment::Image {
                    mime: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                }],
                attachment_revision: 0,
                expand_shortcuts: true,
            },
        );
        let mut replaced = entry.clone();
        replaced.attachment_revision = 1;
        update(
            &mut state,
            Action::Composer(Msg::TurnQueueChanges {
                session,
                changes: vec![hl_core::TurnQueueChange::Enqueued { entry: replaced }],
            }),
        );

        assert!(
            !state
                .composer
                .shared_payloads
                .contains_key(&(session, entry.id)),
            "stale attachment bytes should be dropped when authoritative state arrives"
        );

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");

        assert!(
            state.composer.attachments.is_empty(),
            "same-count attachment replacements must not reuse stale bytes"
        );
        assert!(
            render(&state).contains("hidden attachments are preserved and new ones are appended")
        );
    }

    #[test]
    fn queue_edit_with_incomplete_attachments_only_appends_without_hiding_remote_bytes() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let entry = TurnQueueEntry {
            id: TurnQueueId::from_u128(97),
            kind: TurnQueueKind::Prompt,
            text: "partially known follow-up".into(),
            attachment_count: 2,
            attachment_revision: 0,
        };
        state
            .composer
            .shared_queues
            .insert(session, vec![entry.clone()]);
        state.composer.shared_payloads.insert(
            (session, entry.id),
            super::SharedPromptPayload {
                attachments: vec![Attachment::Image {
                    mime: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                }],
                attachment_revision: 0,
                expand_shortcuts: true,
            },
        );

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        state
            .composer
            .attachments
            .push(Attachment::File(PathBuf::from("added.txt")));
        let effects = press(&mut state, "enter");
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Engine(EngineCommand::SpliceQueuedPromptAttachments {
                    start,
                    remove,
                    insert,
                    ..
                })] if (*start, *remove, insert.len()) == (2, 0, 1)
            ),
            "incomplete attachment state must append at the authoritative end: {effects:?}"
        );
        assert_eq!(
            state.composer.shared_queues.get(&session).unwrap()[0].attachment_count,
            3
        );
    }

    #[test]
    fn queue_edit_with_incomplete_attachments_rejects_unsafe_reordering() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let entry = TurnQueueEntry {
            id: TurnQueueId::from_u128(98),
            kind: TurnQueueKind::Prompt,
            text: "partially known follow-up".into(),
            attachment_count: 2,
            attachment_revision: 0,
        };
        state
            .composer
            .shared_queues
            .insert(session, vec![entry.clone()]);
        state.composer.shared_payloads.insert(
            (session, entry.id),
            super::SharedPromptPayload {
                attachments: vec![Attachment::Image {
                    mime: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                }],
                attachment_revision: 0,
                expand_shortcuts: true,
            },
        );

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        state.composer.attachments.pop();
        let effects = press(&mut state, "enter");
        assert!(effects.is_empty(), "unsafe splice effects: {effects:?}");
        assert_eq!(
            state.composer.editing_shared,
            Some(super::SharedEdit::new((session, entry.id)))
        );
        assert_eq!(
            state.composer.shared_queues.get(&session).unwrap()[0].attachment_count,
            2
        );
    }

    #[test]
    fn queue_edit_ctrl_c_cancels_the_in_place_edit() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue cancel edit");
        press(&mut state, "enter");

        type_text(&mut state, "/queue-edit");
        press(&mut state, "enter");
        assert!(state.composer.editing_shared.is_some());
        press(&mut state, "ctrl+c");

        assert_eq!(state.composer.editing_shared, None);
        assert!(state.composer.input.is_empty());
        assert_eq!(super::queued(&state.composer, session), 1);
    }

    #[test]
    fn queue_edit_restores_a_client_local_prompt_without_a_host_command() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue !echo local");
        press(&mut state, "enter");
        assert_eq!(
            state.composer.queues.get(&session).map_or(0, |q| q.len()),
            1
        );

        type_text(&mut state, "/queue-edit 1");
        let effects = press(&mut state, "enter");

        assert_eq!(effects, Vec::new());
        assert_eq!(state.composer.input.lines().join("\n"), "!echo local");
        assert!(!state.composer.queues.contains_key(&session));
    }

    #[test]
    fn ctrl_enter_does_not_promote_a_queue_when_the_provider_cannot_steer() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let account = state.model.active_session().unwrap().account;
        let mut capabilities = state.model.capabilities.get(&account).unwrap().clone();
        capabilities.steer = false;
        update(
            &mut state,
            Action::Engine(EngineEvent::Capabilities {
                account,
                capabilities,
            }),
        );
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "queued follow-up");
        press(&mut state, "enter");
        assert_eq!(super::queued(&state.composer, session), 1);

        assert_eq!(press(&mut state, "ctrl+enter"), Vec::new());
        assert!(render(&state).contains("cannot interrupt"));
        assert_eq!(super::queued(&state.composer, session), 1);

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(effects.is_empty(), "unexpected effects: {effects:?}");
    }

    #[test]
    fn ctrl_enter_sends_a_queued_steer_or_shell_command_immediately() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /steer narrow the scope");
        press(&mut state, "enter");
        assert_eq!(
            press(&mut state, "ctrl+enter"),
            vec![Effect::Engine(EngineCommand::SteerTurn {
                session,
                text: "narrow the scope".into(),
                attachments: Vec::new(),
            })]
        );

        type_text(&mut state, "/queue !echo queued");
        press(&mut state, "enter");
        let cwd = state.model.active_session().unwrap().cwd.clone();
        assert_eq!(
            press(&mut state, "ctrl+enter"),
            vec![Effect::RunShellCommand {
                session,
                cwd,
                command: "echo queued".into(),
                local_only: false,
            }]
        );
    }

    #[test]
    fn ctrl_enter_keeps_a_queued_steer_when_the_provider_cannot_steer() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let account = state.model.active_session().unwrap().account;
        let mut capabilities = state.model.capabilities.get(&account).unwrap().clone();
        capabilities.steer = false;
        update(
            &mut state,
            Action::Engine(EngineEvent::Capabilities {
                account,
                capabilities,
            }),
        );
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /steer narrow the scope");
        press(&mut state, "enter");

        assert_eq!(press(&mut state, "ctrl+enter"), Vec::new());
        assert!(render(&state).contains("cannot interrupt"));
        assert_eq!(super::queued(&state.composer, session), 1);
    }

    #[test]
    fn ctrl_enter_treats_unknown_slash_text_as_a_natural_follow_up() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /tmp/error.log shows the failure");
        press(&mut state, "enter");

        assert_steer_queued_effect(press(&mut state, "ctrl+enter"), session);
        assert_eq!(super::queued(&state.composer, session), 0);
    }

    #[test]
    fn ctrl_enter_treats_a_bare_shell_prefix_as_natural_language() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue !");
        press(&mut state, "enter");

        assert_eq!(
            press(&mut state, "ctrl+enter"),
            vec![Effect::Engine(EngineCommand::SteerTurn {
                session,
                text: "!".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn ctrl_enter_preserves_shortcut_suppression_with_attachments() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        let attachment = Attachment::File("/tmp/error.log".into());
        state
            .composer
            .queues
            .entry(session)
            .or_default()
            .push_back(super::Prompt {
                text: "/steer narrow the scope".into(),
                attachments: vec![attachment.clone()],
                expand_shortcuts: true,
            });

        assert_eq!(
            press(&mut state, "ctrl+enter"),
            vec![Effect::Engine(EngineCommand::SteerTurn {
                session,
                text: "/steer narrow the scope".into(),
                attachments: vec![attachment],
            })]
        );
    }

    #[test]
    fn ctrl_enter_keeps_a_queued_command_in_place_while_the_turn_is_running() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /review");
        press(&mut state, "enter");
        assert_eq!(super::queued(&state.composer, session), 1);

        assert_eq!(press(&mut state, "ctrl+enter"), Vec::new());
        assert!(render(&state).contains("will run when the current turn finishes"));
        assert_eq!(super::queued(&state.composer, session), 1);
    }

    #[test]
    fn a_queued_local_command_does_not_strand_follow_ups() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /review");
        press(&mut state, "enter");
        type_text(&mut state, "/queue follow up");
        press(&mut state, "enter");

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::Prompt {
                session,
                text: "follow up".into(),
                attachments: Vec::new(),
            })),
            "{effects:?}"
        );
        assert!(render(&state).contains("Code review"));
    }

    #[test]
    fn a_queued_steer_keeps_later_follow_ups_in_the_composer_queue() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /steer narrow the scope");
        press(&mut state, "enter");
        type_text(&mut state, "/queue behind the steer");
        press(&mut state, "enter");

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::SteerTurn {
                session,
                text: "narrow the scope".into(),
                attachments: Vec::new(),
            })),
            "{effects:?}"
        );
        assert!(
            !effects.contains(&Effect::Engine(EngineCommand::Prompt {
                session,
                text: "behind the steer".into(),
                attachments: Vec::new(),
            })),
            "{effects:?}"
        );

        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::Cancelled),
            }),
        );
        assert!(render(&state).contains("behind the steer"));
    }

    #[test]
    fn a_mixed_case_steer_preset_reaches_the_running_turn_immediately() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        state.composer.presets.push(crate::prefs::Preset {
            name: "steer".into(),
            prompt: Some("/Steer narrow the scope".into()),
            model: None,
            effort: None,
            mode: None,
            permission: None,
            fast: false,
        });
        type_text(&mut state, "/presets");
        press(&mut state, "enter");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::SteerTurn {
                session,
                text: "narrow the scope".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn a_queued_session_command_uses_the_originating_chat_context() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let other = state
            .model
            .sessions
            .iter()
            .find(|meta| meta.id != session)
            .unwrap()
            .id;
        let original_cwd = state.model.session(session).unwrap().cwd.clone();
        state
            .model
            .sessions
            .iter_mut()
            .find(|meta| meta.id == other)
            .unwrap()
            .cwd = "/tmp/other-chat".into();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /pwd");
        press(&mut state, "enter");
        update(&mut state, Action::SelectSession(other));

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(
            effects.contains(&Effect::CopyText(
                original_cwd.to_string_lossy().into_owned()
            )),
            "{effects:?}"
        );
    }

    #[test]
    fn a_queued_plan_stays_on_its_chat_and_holds_follow_ups() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let other = state
            .model
            .sessions
            .iter()
            .find(|meta| meta.id != session)
            .unwrap()
            .id;
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /plan inspect the migration");
        press(&mut state, "enter");
        type_text(&mut state, "/queue follow up");
        press(&mut state, "enter");
        update(&mut state, Action::SelectSession(other));
        update(&mut state, Action::Focus(Focus::Composer));

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::SetSessionConfig {
                session,
                setting: SessionSetting::Mode("plan".into()),
            }))
        );
        assert!(effects.contains(&Effect::Engine(EngineCommand::Prompt {
            session,
            text: "inspect the migration".into(),
            attachments: Vec::new(),
        })));
        assert!(!effects.iter().any(|effect| matches!(
            effect,
            Effect::Engine(EngineCommand::Prompt { text, .. }) if text == "follow up"
        )));
        assert_eq!(super::queued(&state.composer, session), 1);
    }

    #[test]
    fn a_bare_queued_plan_does_not_hold_follow_ups() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /plan");
        press(&mut state, "enter");
        type_text(&mut state, "/queue follow up");
        press(&mut state, "enter");

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::SetSessionConfig {
                session,
                setting: SessionSetting::Mode("plan".into()),
            }))
        );
        assert!(effects.contains(&Effect::Engine(EngineCommand::Prompt {
            session,
            text: "follow up".into(),
            attachments: Vec::new(),
        })));
        assert_eq!(super::queued(&state.composer, session), 0);
    }

    #[test]
    fn a_queued_turn_starting_preset_keeps_follow_ups_behind_it() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        state.composer.presets.push(crate::prefs::Preset {
            name: "insights".into(),
            prompt: Some("/insights".into()),
            model: None,
            effort: None,
            mode: None,
            permission: None,
            fast: false,
        });
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /presets 1");
        press(&mut state, "enter");
        type_text(&mut state, "/queue follow up");
        press(&mut state, "enter");

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(effects.contains(&Effect::Engine(EngineCommand::Prompt {
            session,
            text: "/insights".into(),
            attachments: Vec::new(),
        })));
        assert!(!effects.iter().any(|effect| matches!(
            effect,
            Effect::Engine(EngineCommand::Prompt { text, .. }) if text == "follow up"
        )));
        assert_eq!(super::queued(&state.composer, session), 1);
    }

    #[test]
    fn a_queued_shell_preset_does_not_hold_follow_ups() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        state.composer.presets.push(crate::prefs::Preset {
            name: "pwd".into(),
            prompt: Some("!!pwd".into()),
            model: None,
            effort: None,
            mode: None,
            permission: None,
            fast: false,
        });
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /presets 1");
        press(&mut state, "enter");
        type_text(&mut state, "/queue follow up");
        press(&mut state, "enter");

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::RunShellCommand { command, .. } if command == "pwd"
        )));
        assert!(effects.contains(&Effect::Engine(EngineCommand::Prompt {
            session,
            text: "follow up".into(),
            attachments: Vec::new(),
        })));
    }

    #[test]
    fn a_queued_bare_steer_preset_does_not_hold_follow_ups() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        state.composer.presets.push(crate::prefs::Preset {
            name: "steer".into(),
            prompt: Some("/steer".into()),
            model: None,
            effort: None,
            mode: None,
            permission: None,
            fast: false,
        });
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /presets 1");
        press(&mut state, "enter");
        type_text(&mut state, "/queue follow up");
        press(&mut state, "enter");

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(effects.contains(&Effect::Engine(EngineCommand::Prompt {
            session,
            text: "follow up".into(),
            attachments: Vec::new(),
        })));
    }

    #[test]
    fn a_queued_cd_changes_directory_before_follow_ups() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /cd /tmp");
        press(&mut state, "enter");
        type_text(&mut state, "/queue follow up");
        press(&mut state, "enter");

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::ChangeDirectory {
                session,
                cwd: "/tmp".into(),
            }))
        );
        assert!(effects.contains(&Effect::Engine(EngineCommand::Prompt {
            session,
            text: "follow up".into(),
            attachments: Vec::new(),
        })));
    }

    #[test]
    fn a_deferred_preset_command_stays_on_the_originating_chat() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let other = state
            .model
            .sessions
            .iter()
            .find(|meta| meta.id != session)
            .unwrap()
            .id;
        type_text(&mut state, "first");
        press(&mut state, "enter");
        state.composer.presets.push(crate::prefs::Preset {
            name: "model".into(),
            prompt: Some("/model codex-small".into()),
            model: None,
            effort: None,
            mode: None,
            permission: None,
            fast: false,
        });
        type_text(&mut state, "/presets");
        press(&mut state, "enter");
        press(&mut state, "enter");
        update(&mut state, Action::SelectSession(other));

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::SetSessionConfig {
                session,
                setting: SessionSetting::Model("codex-small".into()),
            }))
        );
    }

    #[test]
    fn a_stop_preset_interrupts_the_running_turn() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "first");
        press(&mut state, "enter");
        state.composer.presets.push(crate::prefs::Preset {
            name: "stop".into(),
            prompt: Some("/stop".into()),
            model: None,
            effort: None,
            mode: None,
            permission: None,
            fast: false,
        });
        type_text(&mut state, "/presets");
        press(&mut state, "enter");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::CancelTurn { session })]
        );
    }

    #[test]
    fn a_queued_copy_last_copies_the_originating_chat() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let other = state
            .model
            .sessions
            .iter()
            .find(|meta| meta.id != session)
            .unwrap()
            .id;
        for (chat, text) in [(session, "source reply"), (other, "other reply")] {
            update(
                &mut state,
                Action::Engine(EngineEvent::Agent {
                    session: chat,
                    event: AgentEvent::TextDelta(text.into()),
                }),
            );
        }
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /copy-last");
        press(&mut state, "enter");
        update(&mut state, Action::SelectSession(other));

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::CopyText(text) if text.contains("source reply"))),
            "{effects:?}"
        );
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::CopyText(text) if text.contains("other reply"))),
            "{effects:?}"
        );
    }

    #[test]
    fn a_queued_name_command_renames_the_originating_chat() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let other = state
            .model
            .sessions
            .iter()
            .find(|meta| meta.id != session)
            .unwrap()
            .id;
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/queue /name better title");
        press(&mut state, "enter");
        update(&mut state, Action::SelectSession(other));

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::RenameSession {
                session,
                title: "better title".into(),
            })),
            "{effects:?}"
        );
    }

    #[test]
    fn a_project_mention_inserts_the_folder_without_attaching_it() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active_session().unwrap().clone();
        type_text(&mut state, "@hyp");
        update(
            &mut state,
            Action::Composer(Msg::Files {
                session: session.id,
                paths: vec!["src/lib.rs".into()],
            }),
        );

        press(&mut state, "enter");

        assert_eq!(
            super::draft_text(&state.composer).as_deref(),
            Some("@/home/dev/code/hyperlattice ")
        );
        assert!(state.composer.attachments.is_empty());
    }

    #[test]
    fn a_file_mention_and_clipboard_image_stay_with_the_queued_message() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active_session().unwrap().clone();
        type_text(&mut state, "first");
        press(&mut state, "enter");

        assert_eq!(
            type_text(&mut state, "See @"),
            vec![Effect::ListProjectFiles {
                session: session.id,
                cwd: session.cwd.clone(),
            }]
        );
        type_text(&mut state, "au");
        update(
            &mut state,
            Action::Composer(Msg::Files {
                session: session.id,
                paths: vec!["Cargo.lock".into(), "src/auth.rs".into()],
            }),
        );
        type_text(&mut state, "th");
        press(&mut state, "enter");
        let image = Attachment::Image {
            mime: "image/png".into(),
            data: vec![1, 2, 3].into(),
        };
        update(&mut state, Action::Clipboard(Clip::Image(image.clone())));
        assert!(render(&state).contains("[2 attached]"));
        let (text, attachments) = queued_prompt_effect(press(&mut state, "tab"));
        assert_eq!(text, "See @src/auth.rs");
        assert_eq!(
            attachments,
            vec![Attachment::File(session.cwd.join("src/auth.rs")), image]
        );
        assert!(render(&state).contains("1 queued"));
    }

    #[test]
    fn cancellation_restores_shared_prompt_text_without_a_local_payload() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        let entry = TurnQueueEntry {
            id: TurnQueueId::from_u128(9901),
            kind: TurnQueueKind::Prompt,
            text: "host-only follow-up".into(),
            attachment_count: 0,
            attachment_revision: 0,
        };

        update(
            &mut state,
            Action::Composer(Msg::TurnQueueCancelled {
                session,
                entries: vec![entry],
            }),
        );
        update(&mut state, Action::Composer(Msg::TurnCancelled(session)));

        assert!(render(&state).contains("host-only follow-up"));
        assert!(state.composer.attachments.is_empty());
        assert!(state.composer.suppress_input_shortcuts);
    }

    #[test]
    fn cancelling_a_background_turn_restores_queued_text_to_its_draft() {
        let mut state = booted(100, 30);
        let source = state.model.active.unwrap();
        let other = state
            .model
            .sessions()
            .find(|session| session.id != source)
            .unwrap()
            .id;
        state
            .model
            .status
            .insert(source, hl_core::SessionStatus::Running);
        type_text(&mut state, "remember this");
        assert_queued_host_prompt(press(&mut state, "tab"));

        update(&mut state, Action::SelectSession(other));
        update(&mut state, Action::Composer(Msg::TurnCancelled(source)));
        update(&mut state, Action::SelectSession(source));
        assert!(render(&state).contains("remember this"));
    }

    #[test]
    fn background_cancellation_preserves_a_draft_hidden_by_history() {
        let mut state = booted(100, 30);
        let source = state.model.active.unwrap();
        let other = state
            .model
            .sessions()
            .find(|session| session.id != source)
            .unwrap()
            .id;
        state
            .model
            .status
            .insert(source, hl_core::SessionStatus::Running);
        type_text(&mut state, "remember this");
        assert_queued_host_prompt(press(&mut state, "tab"));
        type_text(&mut state, "original draft");
        press(&mut state, "up");

        update(&mut state, Action::SelectSession(other));
        update(&mut state, Action::Composer(Msg::TurnCancelled(source)));
        update(&mut state, Action::SelectSession(source));
        let screen = render(&state);
        assert!(screen.contains("remember this"));
        assert!(screen.contains("original draft"));
        press(&mut state, "down");
        let screen = render(&state);
        assert!(screen.contains("remember this"));
        assert!(screen.contains("original draft"));
    }

    #[test]
    fn background_cancellation_preserves_edits_to_a_recalled_prompt() {
        let mut state = booted(100, 30);
        let source = state.model.active.unwrap();
        let other = state
            .model
            .sessions()
            .find(|session| session.id != source)
            .unwrap()
            .id;
        state
            .model
            .status
            .insert(source, hl_core::SessionStatus::Running);
        type_text(&mut state, "remember this");
        assert_queued_host_prompt(press(&mut state, "tab"));
        type_text(&mut state, "original draft");
        press(&mut state, "up");
        type_text(&mut state, " edited");

        update(&mut state, Action::SelectSession(other));
        update(&mut state, Action::Composer(Msg::TurnCancelled(source)));
        update(&mut state, Action::SelectSession(source));
        let screen = render(&state);
        assert!(screen.contains("remember this"));
        assert!(screen.contains("edited"));
        press(&mut state, "down");
        let screen = render(&state);
        assert!(screen.contains("remember this"));
        assert!(screen.contains("original draft"));
    }

    #[test]
    fn a_queued_bug_catcher_stays_with_the_originating_chat() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active_session().unwrap().clone();
        let other = state
            .model
            .sessions
            .iter()
            .find(|meta| meta.id != session.id)
            .unwrap()
            .id;
        type_text(&mut state, "first");
        press(&mut state, "enter");
        type_text(&mut state, "/bug-catcher parser state");
        press(&mut state, "tab");
        state.model.active = Some(other);

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session: session.id,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Engine(EngineCommand::StartReview {
                    session: id,
                    target: ReviewTarget::Custom(instructions),
                }) if *id == session.id && instructions.contains("parser state")
            )),
            "unexpected effects: {effects:?}"
        );
    }

    #[test]
    fn bug_catcher_in_an_empty_pane_keeps_the_input_and_explains_why() {
        let mut state = booted(150, 32);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.toggle")),
        );
        assert_eq!(state.model.active, None);
        type_text(&mut state, "/bug-catcher parser state");
        assert!(press(&mut state, "enter").is_empty());
        let screen = render(&state);
        assert!(screen.contains("/bug-catcher parser state"), "{screen}");
        assert!(
            screen.contains("Open or start a chat before running /bug-catcher."),
            "{screen}"
        );
    }

    #[test]
    fn inline_shell_vim_mode_fast_mode_steering_and_double_esc_rewind_work() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        let session = state.model.active_session().unwrap().clone();

        type_text(&mut state, "!git status");
        assert!(render(&state).contains("SHELL!"));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::RunShellCommand {
                session: session.id,
                cwd: session.cwd.clone(),
                command: "git status".into(),
                local_only: false,
            }]
        );

        let effects = press(&mut state, "alt+f");
        assert_eq!(
            effects,
            vec![Effect::Engine(EngineCommand::SetSessionConfig {
                session: session.id,
                setting: SessionSetting::Fast(true),
            })]
        );

        type_text(&mut state, "/vim");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(render(&state).contains("NORMAL"));
        type_text(&mut state, "ihello");
        assert!(render(&state).contains("INSERT"));
        press(&mut state, "esc");
        assert!(render(&state).contains("NORMAL"));
        type_text(&mut state, "0x");
        let effects = press(&mut state, "enter");
        assert_eq!(
            effects,
            vec![Effect::Engine(EngineCommand::Prompt {
                session: session.id,
                text: "ello".into(),
                attachments: Vec::new(),
            })]
        );

        type_text(&mut state, "inudge it");
        let effects = press(&mut state, "enter");
        assert_eq!(
            effects,
            vec![Effect::Engine(EngineCommand::SteerTurn {
                session: session.id,
                text: "nudge it".into(),
                attachments: Vec::new(),
            })]
        );

        type_text(&mut state, "queued");
        assert!(press(&mut state, "alt+enter").is_empty());
        type_text(&mut state, "item");
        assert_eq!(super::queued(&state.composer, session.id), 0);
        assert_queued_host_prompt(press(&mut state, "tab"));
        assert_eq!(super::queued(&state.composer, session.id), 1);
        press(&mut state, "alt+up");
        assert_eq!(super::queued(&state.composer, session.id), 0);
        let screen = render(&state);
        assert!(screen.contains("queued") && screen.contains("item"));
    }

    fn save_prompts(state: &mut crate::app::AppState) {
        let effects = update(
            state,
            Action::Command(crate::commands::Command::new(
                "composer.togglePromptHistory",
            )),
        );
        assert!(effects.contains(&Effect::LoadPromptHistory));
        assert!(state.prefs().save_prompt_history);
    }

    fn saved_prompts(effects: &[Effect]) -> Vec<String> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::AppendPromptHistory(text, _) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn prompt_history_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prompt-history.jsonl");
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        save_prompts(&mut state);
        type_text(&mut state, "rename the parser module");
        let effects = press(&mut state, "enter");
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::Engine(EngineCommand::Prompt { text, .. }) if text == "rename the parser module"
        )));
        let saved = saved_prompts(&effects);
        assert_eq!(saved, vec!["rename the parser module".to_owned()]);
        for text in &saved {
            crate::prompt_history::append(&path, text, false).unwrap();
        }

        let mut restarted = crate::testing::empty(120, 30);
        save_prompts(&mut restarted);
        update(
            &mut restarted,
            Action::Composer(Msg::PromptHistoryLoaded(crate::prompt_history::load(&path))),
        );
        press(&mut restarted, "up");
        assert!(render(&restarted).contains("rename the parser module"));
        press(&mut restarted, "down");
        assert!(!render(&restarted).contains("rename the parser module"));

        press(&mut restarted, "ctrl+r");
        let screen = render(&restarted);
        assert!(screen.contains("Reverse search prompt history"));
        assert!(screen.contains("rename the parser module"));
        press(&mut restarted, "enter");
        assert!(render(&restarted).contains("rename the parser module"));
    }

    #[test]
    fn up_recalls_the_chat_first_then_saved_prompts_without_repeats() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        save_prompts(&mut state);
        update(
            &mut state,
            Action::Composer(Msg::PromptHistoryLoaded(vec![
                crate::prompt_history::Entry::plain("an older saved prompt"),
                crate::prompt_history::Entry::plain(
                    "split the db module into a reader and a writer",
                ),
            ])),
        );
        let mut recalled = Vec::new();
        for _ in 0..4 {
            press(&mut state, "up");
            for effect in press(&mut state, "ctrl+g") {
                if let Effect::EditInExternalEditor { initial } = effect
                    && recalled.last() != Some(&initial)
                {
                    recalled.push(initial);
                }
            }
        }
        assert_eq!(
            recalled,
            vec![
                "split the db module into a reader and a writer".to_owned(),
                "an older saved prompt".to_owned(),
            ]
        );
    }

    #[test]
    fn ctrl_s_stashes_and_restores_input_and_attachments() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        let image = Attachment::Image {
            mime: "image/png".into(),
            data: vec![1, 2, 3].into(),
        };
        update(&mut state, Action::Clipboard(Clip::Image(image.clone())));
        type_text(&mut state, "finish the migration");
        assert!(render(&state).contains("[1 attached]"));

        let effects = press(&mut state, "ctrl+s");
        assert!(effects.contains(&Effect::SavePrefs));
        assert!(!render(&state).contains("finish the migration"));
        assert!(!render(&state).contains("[1 attached]"));
        assert!(render(&state).contains("Stashed the prompt"));

        let effects = press(&mut state, "ctrl+s");
        assert!(effects.contains(&Effect::SavePrefs));
        let entry = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::ReadPromptStashImages(entry) => Some(entry.clone()),
                _ => None,
            })
            .expect("image restore should be asynchronous");
        assert!(!render(&state).contains("finish the migration"));
        update(
            &mut state,
            Action::Composer(Msg::StashRestoreReady {
                entry,
                images: vec![image.clone()],
                missing: 0,
            }),
        );
        assert!(render(&state).contains("finish the migration"));
        assert!(render(&state).contains("[1 attached]"));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "finish the migration".into(),
                attachments: vec![image],
            })]
        );
    }

    #[test]
    fn composer_stash_rejects_arguments_and_clears_whitespace_only_input() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        update(
            &mut state,
            Action::Command(Command::with_arg("composer.stash", "unexpected")),
        );
        assert!(render(&state).contains("does not take arguments"));

        type_text(&mut state, "   ");
        let effects = press(&mut state, "ctrl+s");
        assert!(!effects.contains(&Effect::SavePrefs));
        assert!(state.composer.input.lines().join("\n").is_empty());
        assert!(state.composer.prompt_stash.is_empty());
    }

    #[test]
    fn prompt_stash_image_storage_cap_preserves_the_current_draft() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        state
            .composer
            .prompt_stash
            .push_back(crate::prefs::PromptStashEntry {
                text: "large image draft".into(),
                images: vec![crate::prefs::StashedImage {
                    mime: "image/png".into(),
                    file: PathBuf::from("prompt-stash-images/existing.png"),
                    size_bytes: super::PROMPT_STASH_IMAGE_BYTES_LIMIT,
                }],
                ..crate::prefs::PromptStashEntry::default()
            });
        update(
            &mut state,
            Action::Clipboard(Clip::Image(Attachment::Image {
                mime: "image/png".into(),
                data: vec![1].into(),
            })),
        );
        type_text(&mut state, "keep this draft");
        let effects = press(&mut state, "ctrl+s");
        assert!(!effects.contains(&Effect::SavePrefs));
        assert!(render(&state).contains("keep this draft"));
        assert!(render(&state).contains("image storage is full"));
    }

    #[test]
    fn text_only_stashes_still_work_when_image_storage_is_full() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        state
            .composer
            .prompt_stash
            .push_back(crate::prefs::PromptStashEntry {
                text: "large image draft".into(),
                images: vec![crate::prefs::StashedImage {
                    mime: "image/png".into(),
                    file: PathBuf::from("prompt-stash-images/existing.png"),
                    size_bytes: u64::MAX,
                }],
                ..crate::prefs::PromptStashEntry::default()
            });
        type_text(&mut state, "text only");
        let effects = press(&mut state, "ctrl+s");
        assert!(effects.contains(&Effect::SavePrefs));
        assert_eq!(state.composer.prompt_stash.len(), 2);
    }

    #[test]
    fn ctrl_s_opens_the_stash_menu_when_multiple_prompts_are_saved() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "first draft");
        press(&mut state, "ctrl+s");
        type_text(&mut state, "second draft");
        press(&mut state, "ctrl+s");

        press(&mut state, "ctrl+s");
        let screen = render(&state);
        assert!(screen.contains("Restore a stashed prompt"));
        assert!(screen.contains("first draft"));
        assert!(screen.contains("second draft"));

        press(&mut state, "enter");
        assert!(render(&state).contains("second draft"));
        update(&mut state, Action::Composer(Msg::SetText(String::new())));
        press(&mut state, "ctrl+s");
        assert!(render(&state).contains("first draft"));
    }

    #[test]
    fn a_full_prompt_stash_keeps_the_current_draft() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        state.composer.prompt_stash = (0..super::PROMPT_STASH_LIMIT)
            .map(|index| crate::prefs::PromptStashEntry {
                text: format!("saved {index}"),
                ..crate::prefs::PromptStashEntry::default()
            })
            .collect();
        type_text(&mut state, "keep this draft");
        let effects = press(&mut state, "ctrl+s");
        assert!(!effects.contains(&Effect::SavePrefs));
        assert!(render(&state).contains("keep this draft"));
        assert!(render(&state).contains("Prompt stash is full"));
    }

    #[test]
    fn prompt_stash_round_trips_through_preferences() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        update(
            &mut state,
            Action::Composer(Msg::Attach(Attachment::File(PathBuf::from(
                "/tmp/schema.sql",
            )))),
        );
        type_text(&mut state, "finish the migration");
        press(&mut state, "ctrl+s");

        let mut prefs = Prefs::default();
        write_prefs(&state.composer, &mut prefs);
        assert_eq!(prefs.prompt_stash.len(), 1);
        assert_eq!(prefs.prompt_stash[0].text, "finish the migration");
        assert_eq!(
            prefs.prompt_stash[0].files,
            vec![PathBuf::from("/tmp/schema.sql")]
        );

        let encoded = toml::to_string(&prefs).unwrap();
        let prefs: Prefs = toml::from_str(&encoded).unwrap();
        let mut restored = crate::composer::State::default();
        apply_prefs(&mut restored, &prefs);
        assert_eq!(restored.prompt_stash.len(), 1);
    }

    #[test]
    fn reloading_prefs_turns_prompt_history_off_and_back_on() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        save_prompts(&mut state);
        update(
            &mut state,
            Action::Composer(Msg::PromptHistoryLoaded(vec![
                crate::prompt_history::Entry::plain("remembered prompt"),
            ])),
        );
        let reload = |save_prompt_history| Action::ConfigReloaded {
            keymap: crate::keymap::Keymap::defaults(),
            theme: crate::theme::Theme::dark(),
            themes: vec!["dark".into()],
            prefs: Box::new(crate::prefs::Prefs {
                save_prompt_history,
                ..crate::prefs::Prefs::default()
            }),
        };
        assert!(!update(&mut state, reload(false)).contains(&Effect::LoadPromptHistory));
        press(&mut state, "ctrl+r");
        assert!(!render(&state).contains("remembered prompt"));
        press(&mut state, "esc");
        assert!(update(&mut state, reload(true)).contains(&Effect::LoadPromptHistory));
        assert!(!update(&mut state, reload(true)).contains(&Effect::LoadPromptHistory));
    }

    #[test]
    fn private_and_bare_command_input_is_not_saved() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        save_prompts(&mut state);
        type_text(&mut state, " token is hunter2");
        assert!(saved_prompts(&press(&mut state, "enter")).is_empty());
        type_text(&mut state, "/search");
        assert!(saved_prompts(&press(&mut state, "enter")).is_empty());
    }

    #[test]
    fn an_absolute_path_prompt_is_saved() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        save_prompts(&mut state);
        type_text(&mut state, "/tmp/notes.txt");
        assert_eq!(
            saved_prompts(&press(&mut state, "enter")),
            vec!["/tmp/notes.txt"]
        );
    }

    #[test]
    fn prompt_history_can_be_turned_off_and_cleared() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        save_prompts(&mut state);
        update(
            &mut state,
            Action::Composer(Msg::PromptHistoryLoaded(vec![
                crate::prompt_history::Entry::plain("remembered prompt"),
            ])),
        );

        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new(
                "composer.togglePromptHistory",
            )),
        );
        assert!(effects.contains(&Effect::SavePrefs));
        assert!(!state.prefs().save_prompt_history);
        type_text(&mut state, "do not keep this");
        assert!(saved_prompts(&press(&mut state, "enter")).is_empty());
        update(
            &mut state,
            Action::Composer(Msg::PromptHistoryLoaded(vec![
                crate::prompt_history::Entry::plain("late load"),
            ])),
        );
        press(&mut state, "ctrl+r");
        let screen = render(&state);
        assert!(!screen.contains("remembered prompt"));
        assert!(!screen.contains("late load"));
        press(&mut state, "esc");

        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new(
                "composer.togglePromptHistory",
            )),
        );
        assert!(effects.contains(&Effect::LoadPromptHistory));
        assert!(state.prefs().save_prompt_history);
        update(
            &mut state,
            Action::Composer(Msg::PromptHistoryLoaded(vec![
                crate::prompt_history::Entry::plain("remembered prompt"),
            ])),
        );
        assert_eq!(
            update(
                &mut state,
                Action::Command(crate::commands::Command::new("composer.clearHistory")),
            ),
            vec![Effect::ClearPromptHistory]
        );
        press(&mut state, "ctrl+r");
        assert!(!render(&state).contains("remembered prompt"));
    }

    #[test]
    fn reverse_history_search_and_external_editor_and_double_esc_work() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        press(&mut state, "ctrl+r");
        assert!(render(&state).contains("Reverse search prompt history"));
        press(&mut state, "enter");
        assert!(render(&state).contains("split the db module"));
        assert_eq!(
            press(&mut state, "ctrl+g"),
            vec![Effect::EditInExternalEditor {
                initial: "split the db module into a reader and a writer".into(),
            }]
        );
        update(
            &mut state,
            Action::Composer(Msg::ExternalEdited("edited prompt".into())),
        );
        assert!(render(&state).contains("edited prompt"));
        press(&mut state, "ctrl+c");
        press(&mut state, "esc");
        press(&mut state, "esc");
        assert!(render(&state).contains("Rewind to checkpoint"));
    }

    #[test]
    fn codex_and_pi_composer_controls_work_end_to_end() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");
        let session = state.model.active_session().unwrap().clone();

        type_text(&mut state, "!!pwd");
        assert!(render(&state).contains("LOCAL!"));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::RunShellCommand {
                session: session.id,
                cwd: session.cwd.clone(),
                command: "pwd".into(),
                local_only: true,
            }]
        );

        type_text(&mut state, "/mod");
        press(&mut state, "tab");
        assert!(render(&state).contains("/model "));
        type_text(&mut state, "codex-small --reasoning=high --speed=fast");
        let effects = press(&mut state, "enter");
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::SetSessionConfig {
                session: session.id,
                setting: SessionSetting::Model("codex-small".into()),
            }))
        );
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::SetSessionConfig {
                session: session.id,
                setting: SessionSetting::Effort("high".into()),
            }))
        );
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::SetSessionConfig {
                session: session.id,
                setting: SessionSetting::Fast(true),
            }))
        );

        let effects = press(&mut state, "alt+.");
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Engine(EngineCommand::SetSessionConfig {
                setting: SessionSetting::Effort(_),
                ..
            })
        )));
        let effects = press(&mut state, "alt+,");
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Engine(EngineCommand::SetSessionConfig {
                setting: SessionSetting::Effort(_),
                ..
            })
        )));

        let effects = press(&mut state, "shift+tab");
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Engine(EngineCommand::SetSessionConfig {
                setting: SessionSetting::Mode(_),
                ..
            })
        )));

        let effects = press(&mut state, "alt+]");
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Engine(EngineCommand::SetSessionConfig {
                setting: SessionSetting::Model(_),
                ..
            })
        )));

        type_text(&mut state, "hello world");
        press(&mut state, "ctrl+u");
        assert!(!render(&state).contains("hello world"));
        press(&mut state, "ctrl+y");
        assert!(render(&state).contains("hello world"));
        press(&mut state, "ctrl+c");

        type_text(&mut state, "start turn");
        press(&mut state, "enter");
        type_text(&mut state, "queued follow-up");
        press(&mut state, "tab");
        assert_eq!(super::queued(&state.composer, session.id), 1);
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session: session.id,
                status: hl_core::SessionStatus::Idle,
            }),
        );
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session: session.id,
                event: AgentEvent::TurnEnded(StopReason::Cancelled),
            }),
        );
        assert_eq!(super::queued(&state.composer, session.id), 0);
        assert!(render(&state).contains("queued follow-up"));

        press(&mut state, "ctrl+c");
        assert!(press(&mut state, "ctrl+c").is_empty());
        assert_eq!(press(&mut state, "ctrl+c"), vec![Effect::Quit]);
    }

    #[test]
    fn the_command_bar_editor_adds_moves_and_saves_items() {
        let mut state = booted(120, 30);
        type_text(&mut state, "/statusline");
        press(&mut state, "enter");
        let screen = render(&state);
        assert!(screen.contains("Command bar"));
        assert!(screen.contains("Preview: codex-large  high effort  standard speed"));
        for _ in 0..12 {
            press(&mut state, "down");
        }
        press(&mut state, "space");
        assert!(
            render(&state).contains("Preview: codex-large  high effort  standard speed  Week 55%")
        );
        press(&mut state, "left");
        assert!(
            render(&state)
                .contains("Preview: codex-large  high effort  Week 55% used  standard speed")
        );
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        let screen = render(&state);
        assert!(!screen.contains("Command bar"));
        assert!(
            screen.contains("codex-large · high effort · Week 55% used · standard speed"),
            "{screen}"
        );
        assert_eq!(
            state.prefs().status_line.unwrap(),
            ["model", "effort", "context", "weekly-limit", "speed"]
        );
    }

    #[test]
    fn usage_statusline_chips_follow_the_remaining_preference() {
        let prefs = crate::prefs::Prefs {
            usage_show_remaining: true,
            save_prompt_history: false,
            ..crate::prefs::Prefs::default()
        };
        let mut state = crate::testing::booted_with_prefs(120, 30, prefs);
        press(&mut state, "alt+2");
        type_text(&mut state, "/statusline weekly-limit");
        press(&mut state, "enter");
        assert!(render(&state).contains("Week 45% left"));
    }

    #[test]
    fn scoped_models_statusline_and_presets_modals_work() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+2");

        type_text(&mut state, "/scoped-models");
        press(&mut state, "enter");
        assert!(render(&state).contains("Scoped models"));
        assert_eq!(press(&mut state, "space"), vec![Effect::SavePrefs]);
        assert!(render(&state).contains("[x #1]"));
        assert_eq!(press(&mut state, "ctrl+s"), vec![Effect::SavePrefs]);

        type_text(&mut state, "/statusline model context");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(state.prefs().status_line.as_deref() == Some(&["model".into(), "context".into()]));

        type_text(&mut state, "/presets");
        press(&mut state, "enter");
        assert!(render(&state).contains("Presets"));
        assert_eq!(press(&mut state, "s"), vec![Effect::SavePrefs]);
        assert_eq!(state.prefs().presets.len(), 1);
        press(&mut state, "esc");
    }

    fn templates(state: &crate::app::AppState) -> Vec<(String, String)> {
        state
            .prefs()
            .templates
            .into_iter()
            .map(|template| (template.name, template.text))
            .collect()
    }

    fn send(state: &mut crate::app::AppState) -> String {
        press(state, "enter")
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Engine(
                    EngineCommand::Prompt { text, .. } | EngineCommand::SteerTurn { text, .. },
                ) => Some(text),
                _ => None,
            })
            .expect("the composer sent its text")
    }

    #[test]
    fn the_composer_text_saves_as_a_named_template_and_stays_in_place() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "Explain this module");
        press(&mut state, "alt+enter");
        type_text(&mut state, "in two sentences");
        update(
            &mut state,
            Action::Command(Command::new("composer.saveTemplate")),
        );
        assert!(render(&state).contains("Save prompt template as"));
        type_text(&mut state, "explain");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert_eq!(
            templates(&state),
            vec![(
                "explain".into(),
                "Explain this module\nin two sentences".into()
            )]
        );
        assert_eq!(send(&mut state), "Explain this module\nin two sentences");
    }

    #[test]
    fn save_template_takes_the_lines_below_it_and_overwrites_by_name() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "/save-template Code  Review");
        press(&mut state, "alt+enter");
        type_text(&mut state, "Review the diff for bugs");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(super::is_empty(&state.composer));
        assert!(render(&state).contains("Saved template \"Code Review\""));

        type_text(&mut state, "/save-template code review");
        press(&mut state, "alt+enter");
        type_text(&mut state, "Review the diff for races");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert_eq!(
            templates(&state),
            vec![("code review".into(), "Review the diff for races".into())]
        );
        assert!(render(&state).contains("Updated template \"code review\""));
    }

    #[test]
    fn save_template_without_text_saves_the_last_sent_prompt() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        type_text(&mut state, "Summarize the failing tests");
        assert_eq!(send(&mut state), "Summarize the failing tests");
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::UserMessage("Summarize the failing tests".into()),
            }),
        );
        type_text(&mut state, "/save-template summary");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert_eq!(
            templates(&state),
            vec![("summary".into(), "Summarize the failing tests".into())]
        );
    }

    #[test]
    fn save_template_ignores_an_attachment_only_transcript_placeholder() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
        let session = state.model.active.unwrap();
        let mut transcript = crate::transcript::Transcript::default();
        transcript.push_user("[attachment]");
        state.model.transcripts.insert(session, transcript);
        type_text(&mut state, "/save-template attachment");
        assert_ne!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(state.composer.templates.is_empty());
    }

    #[test]
    fn templates_are_listed_searched_and_inserted_into_the_composer() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "/template");
        press(&mut state, "enter");
        assert!(render(&state).contains("No prompt templates yet"));

        for (name, text) in [
            ("review", "Review the diff"),
            ("plan", "Plan before coding"),
            ("release", "Draft release notes"),
        ] {
            type_text(&mut state, &format!("/save-template {name}"));
            press(&mut state, "alt+enter");
            type_text(&mut state, text);
            assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        }

        type_text(&mut state, "/template");
        press(&mut state, "enter");
        let screen = render(&state);
        assert!(screen.contains("Insert prompt template"), "{screen}");
        for name in ["review", "plan", "release"] {
            assert!(screen.contains(name), "{screen}");
        }
        assert!(screen.contains("Plan before coding"), "{screen}");
        type_text(&mut state, "rel");
        let screen = render(&state);
        assert!(screen.contains("Draft release notes"), "{screen}");
        assert!(!screen.contains("Plan before coding"), "{screen}");
        press(&mut state, "enter");
        assert_eq!(send(&mut state), "Draft release notes");

        type_text(&mut state, "Before: ");
        update(
            &mut state,
            Action::Command(Command::with_arg("composer.template", "PLAN")),
        );
        assert_eq!(send(&mut state), "Before: Plan before coding");

        type_text(&mut state, "/template revi");
        press(&mut state, "enter");
        assert!(render(&state).contains("Insert prompt template"));
        press(&mut state, "enter");
        assert_eq!(send(&mut state), "Review the diff");
    }

    #[test]
    fn templates_survive_a_restart_and_can_be_deleted() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "/save-template triage");
        press(&mut state, "alt+enter");
        type_text(&mut state, "Triage the open issues");
        press(&mut state, "enter");
        let path = std::env::temp_dir().join(format!("hl-templates-{}.toml", SessionId::random()));
        state.prefs().save(&path).unwrap();
        let prefs = crate::prefs::Prefs::load(&path);
        std::fs::remove_file(&path).unwrap();

        let mut restarted = booted(100, 30);
        press(&mut restarted, "alt+4");
        super::apply_prefs(&mut restarted.composer, &prefs);
        type_text(&mut restarted, "/template triage");
        press(&mut restarted, "enter");
        assert_eq!(send(&mut restarted), "Triage the open issues");

        type_text(&mut restarted, "/delete-template TRIAGE");
        assert_eq!(press(&mut restarted, "enter"), vec![Effect::SavePrefs]);
        assert!(templates(&restarted).is_empty());
    }

    #[test]
    fn long_template_names_sharing_a_prefix_stay_separate() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let prefix = "a".repeat(45);
        for (suffix, text) in [("one", "First body"), ("two", "Second body")] {
            type_text(&mut state, &format!("/save-template {prefix}{suffix}"));
            press(&mut state, "alt+enter");
            type_text(&mut state, text);
            assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        }
        assert_eq!(
            templates(&state),
            vec![
                (format!("{prefix}one"), "First body".into()),
                (format!("{prefix}two"), "Second body".into()),
            ]
        );
    }

    #[test]
    fn save_template_with_text_below_a_bare_slash_line_asks_for_a_name() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "/save-template");
        press(&mut state, "alt+enter");
        type_text(&mut state, "Review the diff");
        press(&mut state, "enter");
        assert!(render(&state).contains("Save prompt template as"));
        assert!(templates(&state).is_empty());
        type_text(&mut state, "review");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert_eq!(
            templates(&state),
            vec![("review".into(), "Review the diff".into())]
        );
    }

    #[test]
    fn deferred_template_commands_use_the_originating_chat() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let active = state.model.active.unwrap();
        let other = state
            .model
            .sessions
            .iter()
            .find(|meta| meta.id != active)
            .unwrap()
            .id;
        type_text(&mut state, "/save-template plan");
        press(&mut state, "alt+enter");
        type_text(&mut state, "Plan before coding");
        press(&mut state, "enter");

        type_text(&mut state, "Foreground draft");
        let deferred = |id: &str, arg: &str| {
            let mut command = Command::with_arg(id, arg);
            command.target = Some(other);
            Action::Command(command)
        };
        update(&mut state, deferred("composer.saveTemplate", "background"));
        let expected = state.model.transcripts[&other]
            .user_messages()
            .next()
            .map(str::to_owned);
        let saved = templates(&state)
            .into_iter()
            .find(|(name, _)| name == "background")
            .map(|(_, text)| text);
        assert_eq!(saved, expected);

        update(&mut state, deferred("composer.template", "plan"));
        assert_eq!(send(&mut state), "Foreground draft");
        update(&mut state, Action::SelectSession(other));
        assert!(render(&state).contains("│ Plan before coding"));
    }
}
