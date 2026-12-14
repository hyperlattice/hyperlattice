use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::i18n::{self, Key};
use crate::theme::Role;
use crate::ui;
use hl_core::{
    AgentQuestion, Notice, NoticeLevel, PlanDecision, PlanProposal, PlanStatus, RequestId,
    SessionId,
};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::widgets::{Paragraph, Widget, Wrap};
use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Clone, Debug, Default)]
pub struct State {
    open: Option<Dialog>,
}

#[derive(Clone, Debug)]
enum Dialog {
    Question(QuestionDialog),
    Plan(PlanDialog),
}

#[derive(Clone, Debug)]
struct QuestionDialog {
    session: SessionId,
    request: RequestId,
    title: String,
    questions: Vec<AgentQuestion>,
    step: usize,
    cursor: usize,
    selected: Vec<HashSet<usize>>,
    custom: Vec<String>,
    attachments: Vec<Vec<PathBuf>>,
    attachment_input: String,
    typing_other: bool,
    typing_attachment: bool,
}

#[derive(Clone, Debug)]
struct PlanDialog {
    session: SessionId,
    proposal: PlanProposal,
    cursor: usize,
    feedback: String,
    revising: bool,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    OpenQuestion {
        session: SessionId,
        request: RequestId,
        title: String,
        questions: Vec<AgentQuestion>,
    },
    OpenPlan {
        session: SessionId,
        proposal: PlanProposal,
    },
    QuestionResolved {
        session: SessionId,
        request: RequestId,
    },
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    SessionChanged,
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("dialog.open", "Dialog: open the pending agent prompt"),
        CommandSpec::new("dialog.close", "Dialog: close").hidden(),
    ]
}

pub fn captures_input(state: &State) -> bool {
    state.open.is_some()
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::SessionChanged => {
            state.open = None;
            Vec::new()
        }
        Msg::Command(command) => match command.id.as_str() {
            "dialog.close" => {
                state.open = None;
                Vec::new()
            }
            "dialog.open" => {
                let Some(session) = cx.model.active else {
                    return Vec::new();
                };
                let Some(transcript) = cx.model.active_transcript() else {
                    return Vec::new();
                };
                if let Some(prompt) = transcript.pending_question() {
                    let count = prompt.questions.len();
                    state.open = Some(Dialog::Question(QuestionDialog {
                        session,
                        request: prompt.id.clone(),
                        title: prompt.title.clone(),
                        questions: prompt.questions.clone(),
                        step: 0,
                        cursor: 0,
                        selected: vec![HashSet::new(); count],
                        custom: vec![String::new(); count],
                        attachments: vec![Vec::new(); count],
                        attachment_input: String::new(),
                        typing_other: false,
                        typing_attachment: false,
                    }));
                } else if let Some(proposal) = transcript.pending_plan() {
                    state.open = Some(Dialog::Plan(PlanDialog {
                        session,
                        proposal: proposal.proposal.clone(),
                        cursor: 0,
                        feedback: String::new(),
                        revising: false,
                    }));
                }
                Vec::new()
            }
            _ => Vec::new(),
        },
        Msg::OpenQuestion {
            session,
            request,
            title,
            questions,
        } => {
            if !questions.is_empty() {
                let count = questions.len();
                state.open = Some(Dialog::Question(QuestionDialog {
                    session,
                    request,
                    title,
                    questions,
                    step: 0,
                    cursor: 0,
                    selected: vec![HashSet::new(); count],
                    custom: vec![String::new(); count],
                    attachments: vec![Vec::new(); count],
                    attachment_input: String::new(),
                    typing_other: false,
                    typing_attachment: false,
                }));
            }
            Vec::new()
        }
        Msg::QuestionResolved { session, request } => {
            let mut actions = Vec::new();
            if let Some(Dialog::Question(dialog)) = &state.open
                && dialog.session == session
                && dialog.request == request
            {
                let draft = unfinished_question_draft(dialog);
                if let Some(draft) = &draft {
                    actions.push(Action::InsertComposerText(draft.clone()));
                }
                actions.push(Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: if draft.is_some() {
                        "Question resolved by another client; unfinished answer preserved in the composer"
                            .into()
                    } else {
                        "Question resolved by another client".into()
                    },
                }));
                state.open = None;
            }
            actions
        }
        Msg::OpenPlan { session, proposal } => {
            state.open = Some(Dialog::Plan(PlanDialog {
                session,
                proposal,
                cursor: 0,
                feedback: String::new(),
                revising: false,
            }));
            Vec::new()
        }
        Msg::Paste(text) => {
            match &mut state.open {
                Some(Dialog::Question(dialog)) if dialog.typing_attachment => {
                    dialog
                        .attachment_input
                        .extend(text.chars().filter(|c| !c.is_control()));
                }
                Some(Dialog::Question(dialog)) if dialog.typing_other => {
                    dialog.custom[dialog.step].extend(text.chars().filter(|c| !c.is_control()));
                }
                Some(Dialog::Plan(dialog)) if dialog.revising => {
                    dialog
                        .feedback
                        .extend(text.chars().filter(|c| !c.is_control()));
                }
                _ => {}
            }
            Vec::new()
        }
        Msg::Key(key) => {
            let Some(mut dialog) = state.open.take() else {
                return Vec::new();
            };
            match &mut dialog {
                Dialog::Question(q) => {
                    if let Some(actions) = update_question_key(q, key, cx) {
                        return actions;
                    }
                    state.open = Some(dialog);
                }
                Dialog::Plan(p) => {
                    if let Some(actions) = update_plan_key(p, key) {
                        return actions;
                    }
                    state.open = Some(dialog);
                }
            }
            Vec::new()
        }
        Msg::Mouse(mouse) => {
            if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
                return Vec::new();
            }
            let Some(dialog) = &state.open else {
                return Vec::new();
            };
            let panel = dialog_bounds(dialog, cx.layout.area);
            if !ui::contains(panel, mouse.column, mouse.row) {
                state.open = None;
            }
            Vec::new()
        }
    }
}

fn attachment_path(input: &str, dialog: &QuestionDialog, cx: &UpdateCx) -> Option<PathBuf> {
    let input = input.trim();
    let unquoted = if input.len() >= 2
        && ((input.starts_with('"') && input.ends_with('"'))
            || (input.starts_with('\'') && input.ends_with('\'')))
    {
        &input[1..input.len() - 1]
    } else {
        input
    };
    if unquoted.trim().is_empty() {
        return None;
    }
    let expanded = PathBuf::from(unquoted);
    // `~` belongs to the agent host, which may differ from the terminal host.
    if unquoted == "~"
        || unquoted.starts_with("~/")
        || (cfg!(windows) && unquoted.starts_with("~\\"))
        || expanded.is_absolute()
    {
        Some(expanded)
    } else {
        Some(
            cx.model
                .session(dialog.session)
                .map(|session| session.cwd.join(&expanded))
                .unwrap_or(expanded),
        )
    }
}

fn finish_attachment_input(dialog: &mut QuestionDialog, cx: &UpdateCx) {
    let input = dialog.attachment_input.trim().to_owned();
    if !input.is_empty()
        && dialog.attachments[dialog.step].len() < 100
        && let Some(path) = attachment_path(&input, dialog, cx)
        && !dialog.attachments[dialog.step].contains(&path)
    {
        dialog.attachments[dialog.step].push(path);
    }
    dialog.attachment_input.clear();
    dialog.typing_attachment = false;
}

fn update_question_key(
    dialog: &mut QuestionDialog,
    key: KeyEvent,
    cx: &UpdateCx,
) -> Option<Vec<Action>> {
    let question = &dialog.questions[dialog.step];
    let option_count = question.options.len() + 1;
    let other_index = question.options.len();
    if dialog.typing_attachment {
        match key.code {
            KeyCode::Esc => {
                dialog.attachment_input.clear();
                dialog.typing_attachment = false;
            }
            KeyCode::Backspace => {
                dialog.attachment_input.pop();
            }
            KeyCode::Enter => finish_attachment_input(dialog, cx),
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                dialog.attachment_input.push(c);
            }
            _ => {}
        }
        return None;
    }
    if key.code == KeyCode::Char('o') && key.modifiers.contains(KeyModifiers::CONTROL) {
        dialog.typing_attachment = true;
        dialog.attachment_input.clear();
        return None;
    }
    if key.code == KeyCode::Char('x') && key.modifiers.contains(KeyModifiers::CONTROL) {
        dialog.attachments[dialog.step].pop();
        return None;
    }
    if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
        if dialog.typing_other {
            dialog.typing_other = false;
            if !dialog.custom[dialog.step].trim().is_empty() {
                dialog.selected[dialog.step].clear();
                dialog.selected[dialog.step].insert(other_index);
            }
        }
        return advance_or_submit_question(dialog);
    }
    if dialog.typing_other {
        match key.code {
            KeyCode::Esc => {
                dialog.typing_other = false;
            }
            KeyCode::Backspace => {
                dialog.custom[dialog.step].pop();
            }
            KeyCode::Enter => {
                dialog.typing_other = false;
                if !dialog.custom[dialog.step].trim().is_empty() {
                    dialog.selected[dialog.step].clear();
                    dialog.selected[dialog.step].insert(other_index);
                    return advance_or_submit_question(dialog);
                }
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                dialog.custom[dialog.step].push(c);
            }
            _ => {}
        }
        return None;
    }
    match key.code {
        KeyCode::Esc => return Some(Vec::new()),
        KeyCode::Up | KeyCode::Char('k') => {
            dialog.cursor = dialog.cursor.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            dialog.cursor = (dialog.cursor + 1).min(option_count.saturating_sub(1));
        }
        KeyCode::Left if dialog.step > 0 => {
            dialog.step -= 1;
            dialog.cursor = 0;
        }
        KeyCode::Right | KeyCode::Tab if dialog.step + 1 < dialog.questions.len() => {
            dialog.step += 1;
            dialog.cursor = 0;
        }
        KeyCode::Char(' ') if question.multi_select => {
            if dialog.cursor == other_index {
                dialog.typing_other = true;
            } else if !dialog.selected[dialog.step].remove(&dialog.cursor) {
                dialog.selected[dialog.step].insert(dialog.cursor);
            }
        }
        KeyCode::Char(c @ '1'..='9') => {
            let idx = (c as usize) - ('1' as usize);
            if idx < option_count {
                dialog.cursor = idx;
                if idx == other_index {
                    dialog.typing_other = true;
                } else if question.multi_select {
                    if !dialog.selected[dialog.step].remove(&idx) {
                        dialog.selected[dialog.step].insert(idx);
                    }
                } else {
                    dialog.selected[dialog.step].clear();
                    dialog.selected[dialog.step].insert(idx);
                    return advance_or_submit_question(dialog);
                }
            }
        }
        KeyCode::Enter => {
            if dialog.cursor == other_index {
                dialog.typing_other = true;
                return None;
            }
            if !question.multi_select {
                dialog.selected[dialog.step].clear();
                dialog.selected[dialog.step].insert(dialog.cursor);
            } else if dialog.selected[dialog.step].is_empty() {
                dialog.selected[dialog.step].insert(dialog.cursor);
            }
            return advance_or_submit_question(dialog);
        }
        _ => {}
    }
    None
}

fn selected_answer_parts(
    question: &AgentQuestion,
    chosen: &HashSet<usize>,
    custom: &str,
) -> Vec<String> {
    let other_index = question.options.len();
    let mut parts: Vec<String> = question
        .options
        .iter()
        .enumerate()
        .filter(|(opt_idx, _)| chosen.contains(opt_idx))
        .map(|(_, option)| option.label.clone())
        .collect();
    if chosen.contains(&other_index) && !custom.trim().is_empty() {
        parts.push(custom.trim().to_owned());
    }
    parts
}

fn attachments_answer(attachments: &[PathBuf]) -> Option<String> {
    if attachments.is_empty() {
        return None;
    }
    let mut answer = String::from("Attached files:");
    for path in attachments {
        answer.push_str("\n- ");
        answer.push_str(&path.display().to_string());
    }
    Some(answer)
}

fn answer_with_attachments(answer: String, attachments: &[PathBuf]) -> String {
    let Some(files) = attachments_answer(attachments) else {
        return answer;
    };
    if answer.is_empty() {
        files
    } else {
        format!("{answer}\n\n{files}")
    }
}

fn unfinished_question_draft(dialog: &QuestionDialog) -> Option<String> {
    let multiple = dialog.questions.len() > 1;
    let mut lines: Vec<_> = dialog
        .questions
        .iter()
        .enumerate()
        .filter_map(|(index, question)| {
            let chosen = &dialog.selected[index];
            let custom = dialog.custom[index].trim();
            let mut parts = selected_answer_parts(question, chosen, custom);
            if !custom.is_empty() && !chosen.contains(&question.options.len()) {
                parts.push(custom.to_owned());
            }
            if parts.is_empty() && dialog.attachments[index].is_empty() {
                None
            } else {
                let answer = answer_with_attachments(parts.join(", "), &dialog.attachments[index]);
                Some(if multiple {
                    format!("{}: {answer}", question.header)
                } else {
                    answer
                })
            }
        })
        .collect();
    let unfinished_attachment = dialog.attachment_input.trim();
    if dialog.typing_attachment && !unfinished_attachment.is_empty() {
        let line = format!("Unfinished attachment input: {unfinished_attachment}");
        lines.push(if multiple {
            format!("{}: {line}", dialog.questions[dialog.step].header)
        } else {
            line
        });
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn advance_or_submit_question(dialog: &mut QuestionDialog) -> Option<Vec<Action>> {
    if dialog.step + 1 < dialog.questions.len() {
        dialog.step += 1;
        dialog.cursor = 0;
        return None;
    }
    let answers: Vec<_> = dialog
        .questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let chosen = &dialog.selected[index];
            let parts = selected_answer_parts(question, chosen, &dialog.custom[index]);
            let value = if parts.is_empty() && dialog.attachments[index].is_empty() {
                question
                    .options
                    .first()
                    .map(|o| o.label.clone())
                    .unwrap_or_default()
            } else {
                answer_with_attachments(parts.join(", "), &dialog.attachments[index])
            };
            (question.header.clone(), value)
        })
        .collect();
    if let Some(step) = answers
        .iter()
        .position(|(_, answer)| answer.trim().is_empty())
    {
        dialog.step = step;
        dialog.cursor = dialog.questions[step].options.len();
        dialog.typing_other = true;
        return None;
    }
    Some(vec![Action::AnswerQuestion {
        session: dialog.session,
        request: dialog.request.clone(),
        answers,
    }])
}

fn update_plan_key(dialog: &mut PlanDialog, key: KeyEvent) -> Option<Vec<Action>> {
    if dialog.revising {
        match key.code {
            KeyCode::Esc => dialog.revising = false,
            KeyCode::Backspace => {
                dialog.feedback.pop();
            }
            KeyCode::Enter => {
                let feedback = dialog.feedback.trim().to_owned();
                if !feedback.is_empty() {
                    return Some(vec![Action::AnswerPlan {
                        session: dialog.session,
                        request: dialog.proposal.id.clone(),
                        decision: PlanDecision::Revise(feedback),
                    }]);
                }
                dialog.revising = false;
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                dialog.feedback.push(c);
            }
            _ => {}
        }
        return None;
    }
    let submit = |choice: usize, dialog: &mut PlanDialog| -> Option<Vec<Action>> {
        match choice {
            0 => Some(vec![Action::AnswerPlan {
                session: dialog.session,
                request: dialog.proposal.id.clone(),
                decision: PlanDecision::Approve,
            }]),
            1 => Some(vec![Action::AnswerPlan {
                session: dialog.session,
                request: dialog.proposal.id.clone(),
                decision: PlanDecision::ApproveAutoAccept,
            }]),
            2 => {
                dialog.revising = true;
                None
            }
            _ => Some(Vec::new()),
        }
    };
    match key.code {
        KeyCode::Esc => Some(Vec::new()),
        KeyCode::Up | KeyCode::Char('k') => {
            dialog.cursor = dialog.cursor.saturating_sub(1);
            None
        }
        KeyCode::Down | KeyCode::Char('j') => {
            dialog.cursor = (dialog.cursor + 1).min(2);
            None
        }
        KeyCode::Char('1') => submit(0, dialog),
        KeyCode::Char('2') => submit(1, dialog),
        KeyCode::Char('3') => submit(2, dialog),
        KeyCode::Enter => submit(dialog.cursor, dialog),
        _ => None,
    }
}

fn dialog_bounds(dialog: &Dialog, area: Rect) -> Rect {
    match dialog {
        Dialog::Question(q) => {
            let opts = q
                .questions
                .get(q.step)
                .map_or(2, |item| item.options.len() * 2 + 2);
            let attachment_rows = q
                .attachments
                .get(q.step)
                .is_some_and(|paths| !paths.is_empty()) as usize
                + q.typing_attachment as usize;
            ui::centered(area, 76, (opts as u16 + 8 + attachment_rows as u16).min(24))
        }
        Dialog::Plan(p) => {
            let steps = p.proposal.steps.len().min(10) as u16;
            ui::centered(area, 78, (steps + 12).min(26))
        }
    }
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let Some(dialog) = &state.open else {
        return;
    };
    let panel = dialog_bounds(dialog, area);
    match dialog {
        Dialog::Question(q) => {
            let title = if q.questions.len() > 1 {
                format!("{} ({}/{})", q.title, q.step + 1, q.questions.len())
            } else {
                q.title.clone()
            };
            let Some(inner) = ui::panel(panel, buf, &title, cx.theme) else {
                return;
            };
            let Some(question) = q.questions.get(q.step) else {
                return;
            };
            let attachments = &q.attachments[q.step];
            let attachment_rows =
                u16::from(!attachments.is_empty()) + u16::from(q.typing_attachment);
            let content_bottom = inner.bottom().saturating_sub(attachment_rows + 1);
            let mut y = inner.y;
            let width = usize::from(inner.width);
            if y < content_bottom {
                buf.set_stringn(
                    inner.x,
                    y,
                    format!("[{}] {}", question.header, question.question),
                    width,
                    cx.theme.fg(Role::Text).add_modifier(Modifier::BOLD),
                );
                y += 2;
            }
            let other_index = question.options.len();
            for (idx, option) in question.options.iter().enumerate() {
                if y >= content_bottom {
                    break;
                }
                let active = idx == q.cursor && !q.typing_other;
                let style = if active {
                    cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
                } else {
                    cx.theme.fg(Role::Text)
                };
                let mark = if question.multi_select {
                    if q.selected[q.step].contains(&idx) {
                        "[x]"
                    } else {
                        "[ ]"
                    }
                } else if q.selected[q.step].contains(&idx) {
                    "(●)"
                } else {
                    "( )"
                };
                buf.set_style(Rect::new(inner.x, y, inner.width, 1), style);
                buf.set_stringn(
                    inner.x,
                    y,
                    format!(" {}. {mark} {}", idx + 1, option.label),
                    width,
                    style,
                );
                y += 1;
                if y < content_bottom && !option.description.is_empty() {
                    buf.set_stringn(
                        inner.x + 5,
                        y,
                        &option.description,
                        width.saturating_sub(5),
                        cx.theme.fg(Role::TextMuted),
                    );
                    y += 1;
                }
            }
            if y < content_bottom {
                let active = q.cursor == other_index || q.typing_other;
                let style = if active {
                    cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
                } else {
                    cx.theme.fg(Role::Text)
                };
                let label = if q.typing_other {
                    format!(" {}. Other: {}_", other_index + 1, q.custom[q.step])
                } else if !q.custom[q.step].is_empty() {
                    format!(" {}. Other: {}", other_index + 1, q.custom[q.step])
                } else {
                    format!(
                        " {}. {}",
                        other_index + 1,
                        i18n::t(cx.language, Key::DialogOtherCustomPrompt)
                    )
                };
                buf.set_style(Rect::new(inner.x, y, inner.width, 1), style);
                buf.set_stringn(inner.x, y, label, width, style);
                y += 1;
            }
            if y < inner.bottom().saturating_sub(1) && !attachments.is_empty() {
                let names: Vec<_> = attachments
                    .iter()
                    .take(3)
                    .map(|path| {
                        path.file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect();
                let extra = attachments.len().saturating_sub(names.len());
                let suffix = if extra > 0 {
                    format!(" +{extra}")
                } else {
                    String::new()
                };
                buf.set_stringn(
                    inner.x,
                    y,
                    format!(" Attachments: {}{suffix}", names.join(", ")),
                    width,
                    cx.theme.fg(Role::TextMuted),
                );
                y += 1;
            }
            if y < inner.bottom().saturating_sub(1) && q.typing_attachment {
                buf.set_style(
                    Rect::new(inner.x, y, inner.width, 1),
                    cx.theme.fg(Role::Accent),
                );
                buf.set_stringn(
                    inner.x,
                    y,
                    format!(
                        " {}: {}_",
                        i18n::t(cx.language, Key::DialogAttachFilePrompt),
                        q.attachment_input
                    ),
                    width,
                    cx.theme.fg(Role::Accent),
                );
            }
            if inner.height > 1 {
                let hint = if q.typing_attachment {
                    i18n::t(cx.language, Key::DialogAttachFileHint)
                } else if q.typing_other {
                    i18n::t(cx.language, Key::DialogConfirmCustomAnswer)
                } else if question.multi_select {
                    i18n::t(cx.language, Key::DialogQuestionMultiHint)
                } else {
                    i18n::t(cx.language, Key::DialogQuestionSingleHint)
                };
                buf.set_stringn(
                    inner.x,
                    inner.bottom() - 1,
                    hint,
                    width,
                    cx.theme.fg(Role::TextFaint),
                );
            }
        }
        Dialog::Plan(p) => {
            let Some(inner) = ui::panel(panel, buf, &p.proposal.title, cx.theme) else {
                return;
            };
            let width = usize::from(inner.width);
            let mut y = inner.y;
            if y < inner.bottom().saturating_sub(4) && !p.proposal.summary.is_empty() {
                let summary_area = Rect::new(inner.x, y, inner.width, 2.min(inner.height));
                Paragraph::new(p.proposal.summary.as_str())
                    .style(cx.theme.fg(Role::TextMuted))
                    .wrap(Wrap { trim: true })
                    .render(summary_area, buf);
                y += 2;
            }
            for (idx, step) in p.proposal.steps.iter().enumerate() {
                if y >= inner.bottom().saturating_sub(5) {
                    break;
                }
                let mark = match step.status {
                    PlanStatus::Completed => "✓",
                    PlanStatus::InProgress => "▸",
                    PlanStatus::Pending => "○",
                };
                buf.set_stringn(
                    inner.x + 1,
                    y,
                    format!("{mark} {}. {}", idx + 1, step.content),
                    width.saturating_sub(1),
                    cx.theme.fg(Role::Text),
                );
                y += 1;
            }
            y = y.saturating_add(1);
            if p.revising {
                if y < inner.bottom().saturating_sub(1) {
                    buf.set_stringn(
                        inner.x,
                        y,
                        format!("Revision feedback: {}_", p.feedback),
                        width,
                        cx.theme.fg(Role::Accent),
                    );
                }
            } else {
                let choices = [
                    format!("1. {}", i18n::t(cx.language, Key::DialogPlanApproveBuild)),
                    format!(
                        "2. {}",
                        i18n::t(cx.language, Key::DialogPlanApproveAutoAccept)
                    ),
                    format!("3. {}", i18n::t(cx.language, Key::DialogPlanRevisePrompt)),
                ];
                for (idx, label) in choices.iter().enumerate() {
                    if y >= inner.bottom().saturating_sub(1) {
                        break;
                    }
                    let style = if idx == p.cursor {
                        cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
                    } else {
                        cx.theme.fg(Role::Text)
                    };
                    buf.set_style(Rect::new(inner.x, y, inner.width, 1), style);
                    buf.set_stringn(inner.x + 1, y, label, width.saturating_sub(1), style);
                    y += 1;
                }
            }
            if inner.height > 1 {
                let hint = if p.revising {
                    i18n::t(cx.language, Key::DialogPlanSendRevisionHint)
                } else {
                    i18n::t(cx.language, Key::DialogPlanChoiceHint)
                };
                buf.set_stringn(
                    inner.x,
                    inner.bottom() - 1,
                    hint,
                    width,
                    cx.theme.fg(Role::TextFaint),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::app::{Action, Effect, update};
    use crate::testing::{booted, press, render, type_text};
    use hl_core::{
        AgentEvent, AgentQuestion, EngineCommand, EngineEvent, PlanDecision, PlanItem,
        PlanProposal, PlanStatus, QuestionOption, RequestId, SessionSetting,
    };

    #[test]
    fn question_dialog_submits_selected_and_custom_answers() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: RequestId::new("q1"),
                    title: "Pick strategy".into(),
                    questions: vec![AgentQuestion {
                        header: "Retry".into(),
                        question: "Which backoff?".into(),
                        options: vec![
                            QuestionOption {
                                label: "Exponential".into(),
                                description: "Doubles each wait".into(),
                            },
                            QuestionOption {
                                label: "Linear".into(),
                                description: "Constant wait".into(),
                            },
                        ],
                        multi_select: false,
                    }],
                },
            }),
        );
        let screen = render(&state);
        assert!(screen.contains("Pick strategy") && screen.contains("Exponential"));
        assert_eq!(
            press(&mut state, "2"),
            vec![Effect::Engine(EngineCommand::RespondQuestion {
                session,
                request: RequestId::new("q1"),
                answers: vec![("Retry".into(), "Linear".into())].into(),
            })]
        );
        assert!(render(&state).contains("Retry: Linear"));
    }

    #[test]
    fn optionless_question_rejects_a_blank_submission_until_text_is_entered() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: RequestId::new("q-blank"),
                    title: "Name deployment".into(),
                    questions: vec![AgentQuestion {
                        header: "Deployment".into(),
                        question: "What should this deployment be named?".into(),
                        options: Vec::new(),
                        multi_select: false,
                    }],
                },
            }),
        );

        assert!(press(&mut state, "ctrl+s").is_empty());
        assert!(super::captures_input(&state.dialog));
        assert!(render(&state).contains("Other: _"));

        type_text(&mut state, "staging");
        assert_eq!(
            press(&mut state, "ctrl+s"),
            vec![Effect::Engine(EngineCommand::RespondQuestion {
                session,
                request: RequestId::new("q-blank"),
                answers: vec![("Deployment".into(), "staging".into())].into(),
            })]
        );
    }

    #[test]
    fn empty_custom_entry_does_not_leak_into_the_next_question() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        let option = || QuestionOption {
            label: "First".into(),
            description: String::new(),
        };
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: RequestId::new("q-two-step"),
                    title: "Pick settings".into(),
                    questions: vec![
                        AgentQuestion {
                            header: "One".into(),
                            question: "First question?".into(),
                            options: vec![option()],
                            multi_select: false,
                        },
                        AgentQuestion {
                            header: "Two".into(),
                            question: "Second question?".into(),
                            options: vec![option()],
                            multi_select: false,
                        },
                    ],
                },
            }),
        );

        press(&mut state, "2");
        assert!(press(&mut state, "ctrl+s").is_empty());
        assert_eq!(
            press(&mut state, "1"),
            vec![Effect::Engine(EngineCommand::RespondQuestion {
                session,
                request: RequestId::new("q-two-step"),
                answers: vec![
                    ("One".into(), "First".into()),
                    ("Two".into(), "First".into()),
                ]
                .into(),
            })]
        );
    }

    #[test]
    fn home_relative_question_attachments_keep_the_agent_visible_tilde() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: RequestId::new("q-home-file"),
                    title: "Pick strategy".into(),
                    questions: vec![AgentQuestion {
                        header: "Retry".into(),
                        question: "Which file should guide the retry?".into(),
                        options: vec![QuestionOption {
                            label: "Exponential".into(),
                            description: String::new(),
                        }],
                        multi_select: false,
                    }],
                },
            }),
        );

        press(&mut state, "ctrl+o");
        type_text(&mut state, "~/notes.txt");
        press(&mut state, "enter");
        assert_eq!(
            press(&mut state, "ctrl+s"),
            vec![Effect::Engine(EngineCommand::RespondQuestion {
                session,
                request: RequestId::new("q-home-file"),
                answers: vec![("Retry".into(), "Attached files:\n- ~/notes.txt".into(),)].into(),
            })]
        );
    }

    #[test]
    fn empty_quoted_attachment_does_not_satisfy_a_blank_answer() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: RequestId::new("q-empty-file"),
                    title: "Name deployment".into(),
                    questions: vec![AgentQuestion {
                        header: "Deployment".into(),
                        question: "What should this deployment be named?".into(),
                        options: Vec::new(),
                        multi_select: false,
                    }],
                },
            }),
        );

        for input in ["\"\"", "\"   \""] {
            press(&mut state, "ctrl+o");
            type_text(&mut state, input);
            press(&mut state, "enter");
            assert!(!render(&state).contains("Attachments:"));
            assert!(press(&mut state, "ctrl+s").is_empty());
        }
        assert!(super::captures_input(&state.dialog));
    }

    #[test]
    fn remote_resolution_preserves_an_unfinished_attachment_input() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        let request = RequestId::new("shared-unfinished-file");
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: request.clone(),
                    title: "Pick strategy".into(),
                    questions: vec![AgentQuestion {
                        header: "Retry".into(),
                        question: "Which backoff?".into(),
                        options: vec![QuestionOption {
                            label: "Exponential".into(),
                            description: String::new(),
                        }],
                        multi_select: false,
                    }],
                },
            }),
        );
        press(&mut state, "ctrl+o");
        type_text(&mut state, "fixtures/part");

        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionResolved {
                    id: request,
                    answers: vec![("Retry".into(), "Exponential".into())].into(),
                },
            }),
        );

        assert_eq!(
            crate::composer::draft_text(&state.composer).as_deref(),
            Some("Unfinished attachment input: fixtures/part")
        );
    }

    #[test]
    fn attachment_rows_remain_visible_with_a_tall_option_list() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: RequestId::new("q-tall-file"),
                    title: "Pick strategy".into(),
                    questions: vec![AgentQuestion {
                        header: "Retry".into(),
                        question: "Which backoff?".into(),
                        options: (0..8)
                            .map(|index| QuestionOption {
                                label: format!("Option {index}"),
                                description: format!("Description {index}"),
                            })
                            .collect(),
                        multi_select: false,
                    }],
                },
            }),
        );

        press(&mut state, "ctrl+o");
        type_text(&mut state, "notes.txt");
        press(&mut state, "enter");
        press(&mut state, "ctrl+o");
        let screen = render(&state);
        assert!(screen.contains("Attachments: notes.txt"), "{screen}");
        assert!(screen.contains("Attach file path:"), "{screen}");
    }

    #[test]
    fn question_dialog_submits_file_attachments_without_an_answer() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        let cwd = state.model.session(session).unwrap().cwd.clone();
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: RequestId::new("q-files"),
                    title: "Pick strategy".into(),
                    questions: vec![AgentQuestion {
                        header: "Retry".into(),
                        question: "Which backoff?".into(),
                        options: vec![QuestionOption {
                            label: "Exponential".into(),
                            description: "Doubles each wait".into(),
                        }],
                        multi_select: false,
                    }],
                },
            }),
        );

        press(&mut state, "ctrl+o");
        type_text(&mut state, "src/main.rs");
        press(&mut state, "enter");
        assert!(render(&state).contains("Attachments: main.rs"));

        let expected = format!("Attached files:\n- {}", cwd.join("src/main.rs").display());
        assert_eq!(
            press(&mut state, "ctrl+s"),
            vec![Effect::Engine(EngineCommand::RespondQuestion {
                session,
                request: RequestId::new("q-files"),
                answers: vec![("Retry".into(), expected)].into(),
            })]
        );
    }

    #[test]
    fn question_dialog_combines_custom_answers_and_file_attachments() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        let cwd = state.model.session(session).unwrap().cwd.clone();
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: RequestId::new("q-custom-files"),
                    title: "Pick strategy".into(),
                    questions: vec![AgentQuestion {
                        header: "Retry".into(),
                        question: "Which backoff?".into(),
                        options: vec![QuestionOption {
                            label: "Exponential".into(),
                            description: "Doubles each wait".into(),
                        }],
                        multi_select: false,
                    }],
                },
            }),
        );

        press(&mut state, "2");
        type_text(&mut state, "use jittered retries");
        press(&mut state, "ctrl+o");
        type_text(&mut state, "fixtures/example folder");
        press(&mut state, "enter");
        assert_eq!(
            press(&mut state, "ctrl+s"),
            vec![Effect::Engine(EngineCommand::RespondQuestion {
                session,
                request: RequestId::new("q-custom-files"),
                answers: vec![(
                    "Retry".into(),
                    format!(
                        "use jittered retries\n\nAttached files:\n- {}",
                        cwd.join("fixtures/example folder").display()
                    ),
                )]
                .into(),
            })]
        );
    }

    #[test]
    fn remote_question_resolution_preserves_attachments_in_the_composer() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        let cwd = state.model.session(session).unwrap().cwd.clone();
        let request = RequestId::new("shared-files-q1");
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: request.clone(),
                    title: "Pick strategy".into(),
                    questions: vec![AgentQuestion {
                        header: "Retry".into(),
                        question: "Which backoff?".into(),
                        options: vec![QuestionOption {
                            label: "Exponential".into(),
                            description: "Doubles each wait".into(),
                        }],
                        multi_select: false,
                    }],
                },
            }),
        );
        press(&mut state, "ctrl+o");
        type_text(&mut state, "notes.txt");
        press(&mut state, "enter");

        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionResolved {
                    id: request,
                    answers: vec![("Retry".into(), "Exponential".into())].into(),
                },
            }),
        );

        let expected = format!("Attached files:\n- {}", cwd.join("notes.txt").display());
        assert_eq!(
            crate::composer::draft_text(&state.composer).as_deref(),
            Some(expected.as_str())
        );
    }

    #[test]
    fn question_dialog_closes_when_another_client_resolves_it() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        let request = RequestId::new("shared-q1");
        let question = AgentQuestion {
            header: "Retry".into(),
            question: "Which backoff?".into(),
            options: vec![QuestionOption {
                label: "Exponential".into(),
                description: "Doubles each wait".into(),
            }],
            multi_select: false,
        };
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: request.clone(),
                    title: "Pick strategy".into(),
                    questions: vec![question],
                },
            }),
        );
        assert!(super::captures_input(&state.dialog));

        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionResolved {
                    id: request,
                    answers: vec![("Retry".into(), "Exponential".into())].into(),
                },
            }),
        );
        assert!(!super::captures_input(&state.dialog));
        assert!(render(&state).contains("Retry: Exponential"));
    }

    #[test]
    fn remote_question_resolution_preserves_an_unfinished_answer_in_the_composer() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        let request = RequestId::new("shared-draft-q1");
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: request.clone(),
                    title: "Pick strategy".into(),
                    questions: vec![AgentQuestion {
                        header: "Retry".into(),
                        question: "Which backoff?".into(),
                        options: vec![QuestionOption {
                            label: "Exponential".into(),
                            description: "Doubles each wait".into(),
                        }],
                        multi_select: false,
                    }],
                },
            }),
        );
        press(&mut state, "2");
        type_text(&mut state, "use jittered exponential backoff");

        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionResolved {
                    id: request,
                    answers: vec![("Retry".into(), "Exponential".into())].into(),
                },
            }),
        );

        assert!(!super::captures_input(&state.dialog));
        assert_eq!(
            crate::composer::draft_text(&state.composer).as_deref(),
            Some("use jittered exponential backoff")
        );
        assert!(render(&state).contains("unfinished answer preserved"));
    }

    #[test]
    fn plan_dialog_supports_auto_accept_and_revision() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        let proposal = PlanProposal {
            id: RequestId::new("p1"),
            title: "Retry refactor".into(),
            summary: "Extract retry helper".into(),
            steps: vec![PlanItem {
                content: "Create src/retry.rs".into(),
                status: PlanStatus::Pending,
            }],
        };
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::PlanProposal(proposal.clone()),
            }),
        );
        assert!(render(&state).contains("Approve plan and auto-accept edits"));
        assert_eq!(
            press(&mut state, "2"),
            vec![
                Effect::Engine(EngineCommand::SetSessionConfig {
                    session,
                    setting: SessionSetting::Permission("accept-edits".into()),
                }),
                Effect::Engine(EngineCommand::RespondPlan {
                    session,
                    request: RequestId::new("p1"),
                    decision: PlanDecision::ApproveAutoAccept,
                }),
            ]
        );

        let proposal2 = PlanProposal {
            id: RequestId::new("p2"),
            ..proposal
        };
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::PlanProposal(proposal2),
            }),
        );
        press(&mut state, "3");
        type_text(&mut state, "add jitter");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::RespondPlan {
                session,
                request: RequestId::new("p2"),
                decision: PlanDecision::Revise("add jitter".into()),
            })]
        );
    }
}
