use crate::app::{Action, Effect, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::layout::review_body;
use crate::theme::Role;
use crate::ui;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Widget};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub status: [u8; 2],
    pub path: PathBuf,
    pub previous: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Query {
    Status,
    Patch(Change),
    Stage(PathBuf),
    Unstage(PathBuf),
    Discard(PathBuf),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Source {
    #[default]
    Git,
    Session,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub id: u64,
    pub cwd: PathBuf,
    pub query: Query,
}

#[derive(Clone, Debug)]
pub enum Reply {
    Status { root: PathBuf, files: Vec<Change> },
    Patch(String),
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Loaded(u64, Result<Reply, String>),
}

#[derive(Default)]
pub struct State {
    generation: u64,
    open: Option<Review>,
}

struct Review {
    cwd: PathBuf,
    source: Source,
    files: Vec<Change>,
    selected: usize,
    page: Page,
    pending: bool,
    error: Option<String>,
}

enum Page {
    Files,
    Patch { text: String, row: u16, col: u16 },
}

pub fn commands() -> Vec<CommandSpec> {
    [
        ("review.open", "Git changes: review the active workspace"),
        ("review.refresh", "Git changes: refresh"),
        ("review.patch", "Git changes: open the selected patch"),
        (
            "review.attach",
            "Git changes: attach the selected file to the draft",
        ),
        (
            "review.toggleSource",
            "Git changes: switch between Git and session diffs",
        ),
        ("review.stage", "Git changes: stage the selected file"),
        ("review.unstage", "Git changes: unstage the selected file"),
        ("review.discard", "Git changes: discard unstaged changes"),
        (
            "review.edit",
            "Git changes: open the selected file in editor",
        ),
        ("review.back", "Git changes: go back"),
        ("review.up", "Git changes: previous row"),
        ("review.down", "Git changes: next row"),
        ("review.pageUp", "Git changes: previous page"),
        ("review.pageDown", "Git changes: next page"),
        ("review.left", "Git changes: scroll left"),
        ("review.right", "Git changes: scroll right"),
    ]
    .into_iter()
    .map(|(id, title)| {
        let spec = CommandSpec::new(id, title);
        if id == "review.open" {
            spec
        } else {
            spec.hidden()
        }
    })
    .collect()
}

pub fn captures_input(state: &State) -> bool {
    state.open.is_some()
}

fn dispatch(id: &str) -> Vec<Action> {
    vec![Action::Command(Command::new(id))]
}

fn selected_path(open: &Review, cx: &UpdateCx) -> Option<PathBuf> {
    match open.source {
        Source::Git => open
            .files
            .get(open.selected)
            .map(|file| open.cwd.join(&file.path)),
        Source::Session => cx
            .model
            .active_transcript()
            .and_then(|t| t.diffs().get(open.selected).map(|d| open.cwd.join(&d.path))),
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(command) if command.id == "review.open" => {
            let Some(cwd) = cx.model.active_session().map(|session| session.cwd.clone()) else {
                return vec![Action::Notify(hl_core::Notice {
                    level: hl_core::NoticeLevel::Info,
                    text: "Open a session to review its Git changes.".into(),
                })];
            };
            state.open = Some(Review {
                cwd,
                source: Source::Git,
                files: Vec::new(),
                selected: 0,
                page: Page::Files,
                pending: false,
                error: None,
            });
            return dispatch("review.refresh");
        }
        Msg::Key(key) => {
            let id = match key.code {
                KeyCode::Esc => "review.back",
                KeyCode::Enter => "review.patch",
                KeyCode::Tab => "review.toggleSource",
                KeyCode::Char('r') => "review.refresh",
                KeyCode::Char('s') => "review.stage",
                KeyCode::Char('u') => "review.unstage",
                KeyCode::Char('d') => "review.discard",
                KeyCode::Char('e') => "review.edit",
                KeyCode::Char('a') => "review.attach",
                KeyCode::Char('c') => return dispatch("git.commit"),
                KeyCode::Char('P') => return dispatch("git.push"),
                KeyCode::Char('p') => return dispatch("git.pr"),
                KeyCode::Up => "review.up",
                KeyCode::Down => "review.down",
                KeyCode::PageUp => "review.pageUp",
                KeyCode::PageDown => "review.pageDown",
                KeyCode::Left => "review.left",
                KeyCode::Right => "review.right",
                _ => return Vec::new(),
            };
            return dispatch(id);
        }
        Msg::Mouse(mouse) => {
            let id = match mouse.kind {
                MouseEventKind::ScrollUp => "review.up",
                MouseEventKind::ScrollDown => "review.down",
                _ => return Vec::new(),
            };
            return dispatch(id);
        }
        _ => {}
    }

    let Some(open) = &mut state.open else {
        return Vec::new();
    };
    let query = match msg {
        Msg::Loaded(id, reply) if id == state.generation => {
            open.pending = false;
            match reply {
                Ok(Reply::Status { root, files }) => {
                    let selected = open.files.get(open.selected).map(|file| &file.path);
                    open.selected = selected
                        .and_then(|path| files.iter().position(|file| &file.path == path))
                        .unwrap_or(0);
                    open.cwd = root;
                    open.files = files;
                }
                Ok(Reply::Patch(text)) => {
                    open.page = Page::Patch {
                        text,
                        row: 0,
                        col: 0,
                    }
                }
                Err(error) => open.error = Some(error),
            }
            return Vec::new();
        }
        Msg::Command(command) => match command.id.as_str() {
            "review.toggleSource" => {
                open.source = match open.source {
                    Source::Git => Source::Session,
                    Source::Session => Source::Git,
                };
                open.selected = 0;
                open.page = Page::Files;
                open.error = None;
                if open.source == Source::Git {
                    Query::Status
                } else {
                    open.pending = false;
                    return Vec::new();
                }
            }
            "review.refresh" => match open.source {
                Source::Git => match &open.page {
                    Page::Files => Query::Status,
                    Page::Patch { .. } => Query::Patch(open.files[open.selected].clone()),
                },
                Source::Session => return Vec::new(),
            },
            "review.patch" if !open.pending && matches!(open.page, Page::Files) => {
                match open.source {
                    Source::Git => {
                        let Some(file) = open.files.get(open.selected) else {
                            return Vec::new();
                        };
                        Query::Patch(file.clone())
                    }
                    Source::Session => {
                        let diffs = cx
                            .model
                            .active_transcript()
                            .map(crate::transcript::Transcript::diffs)
                            .unwrap_or_default();
                        let Some(diff) = diffs.get(open.selected) else {
                            return Vec::new();
                        };
                        let text = similar::TextDiff::from_lines(
                            diff.old_text.as_deref().unwrap_or_default(),
                            &diff.new_text,
                        )
                        .unified_diff()
                        .header(
                            &format!("a/{}", diff.path.display()),
                            &format!("b/{}", diff.path.display()),
                        )
                        .to_string();
                        open.page = Page::Patch {
                            text,
                            row: 0,
                            col: 0,
                        };
                        return Vec::new();
                    }
                }
            }
            "review.stage" if open.source == Source::Git && !open.pending => {
                let Some(file) = open.files.get(open.selected) else {
                    return Vec::new();
                };
                Query::Stage(file.path.clone())
            }
            "review.unstage" if open.source == Source::Git && !open.pending => {
                let Some(file) = open.files.get(open.selected) else {
                    return Vec::new();
                };
                Query::Unstage(file.path.clone())
            }
            "review.discard" if open.source == Source::Git && !open.pending => {
                let Some(file) = open.files.get(open.selected) else {
                    return Vec::new();
                };
                Query::Discard(file.path.clone())
            }
            "review.attach" => {
                return selected_path(open, cx)
                    .map(|path| {
                        vec![
                            Action::Composer(crate::composer::Msg::Attach(
                                hl_core::Attachment::File(path.clone()),
                            )),
                            Action::Notify(hl_core::Notice {
                                level: hl_core::NoticeLevel::Success,
                                text: format!("Attached {} to the draft.", display_path(&path)),
                            }),
                        ]
                    })
                    .unwrap_or_default();
            }
            "review.edit" => {
                return selected_path(open, cx)
                    .map(|path| Action::Effect(Effect::OpenInEditor(path)))
                    .into_iter()
                    .collect();
            }
            "review.back" => {
                state.generation += 1;
                if matches!(open.page, Page::Files) {
                    state.open = None;
                } else {
                    open.page = Page::Files;
                    open.pending = false;
                    open.error = None;
                }
                return Vec::new();
            }
            id => {
                let session_count = cx.model.active_transcript().map_or(0, |t| t.diffs().len());
                scroll(open, id, review_body(cx.layout.area).height, session_count);
                return Vec::new();
            }
        },
        _ => return Vec::new(),
    };
    open.error = None;
    open.pending = true;
    state.generation += 1;
    vec![Action::Effect(Effect::Review(Request {
        id: state.generation,
        cwd: open.cwd.clone(),
        query,
    }))]
}

fn scroll(open: &mut Review, id: &str, page_height: u16, session_count: usize) {
    let page_height = page_height.max(1);
    let delta = match id {
        "review.up" => -1,
        "review.down" => 1,
        "review.pageUp" => -(page_height as isize),
        "review.pageDown" => page_height as isize,
        _ => 0,
    };
    match &mut open.page {
        Page::Files => {
            if !open.pending {
                let len = match open.source {
                    Source::Git => open.files.len(),
                    Source::Session => session_count,
                };
                open.selected = open
                    .selected
                    .saturating_add_signed(delta)
                    .min(len.saturating_sub(1));
            }
        }
        Page::Patch { text, row, col } => {
            let limit = text
                .lines()
                .count()
                .saturating_sub(usize::from(page_height));
            *row = (usize::from(*row).saturating_add_signed(delta).min(limit)) as u16;
            *col = match id {
                "review.left" => col.saturating_sub(8),
                "review.right" => col.saturating_add(8),
                _ => *col,
            };
        }
    }
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let Some(open) = &state.open else {
        return;
    };
    let session_diffs = cx
        .model
        .active_transcript()
        .map(crate::transcript::Transcript::diffs)
        .unwrap_or_default();
    let title = match (&open.source, &open.page) {
        (Source::Git, Page::Files) => "Git changes [Working tree]".to_owned(),
        (Source::Session, Page::Files) => format!("Session diffs ({} files)", session_diffs.len()),
        (Source::Git, Page::Patch { .. }) => format!(
            "Git changes · {}",
            open.files
                .get(open.selected)
                .map_or_else(String::new, |f| display_path(&f.path))
        ),
        (Source::Session, Page::Patch { .. }) => format!(
            "Session diff · {}",
            session_diffs
                .get(open.selected)
                .map_or_else(String::new, |d| display_path(&d.path))
        ),
    };
    let Some(inner) = ui::panel(area, buf, &title, cx.theme) else {
        return;
    };
    let body = review_body(area);
    let notice = match open.source {
        Source::Git => {
            if open.pending {
                Some(("Reading Git…", Role::TextMuted))
            } else if let Some(error) = &open.error {
                Some((error.as_str(), Role::Error))
            } else if open.files.is_empty() {
                Some(("Working tree is clean.", Role::TextMuted))
            } else {
                None
            }
        }
        Source::Session => {
            if session_diffs.is_empty() {
                Some((
                    "No file diffs recorded in this session yet.",
                    Role::TextMuted,
                ))
            } else {
                None
            }
        }
    };
    if let Some((text, role)) = notice {
        Paragraph::new(text)
            .style(cx.theme.fg(role))
            .wrap(ratatui::widgets::Wrap { trim: true })
            .render(body, buf);
    } else {
        match &open.page {
            Page::Files => match open.source {
                Source::Git => {
                    let first = open
                        .selected
                        .saturating_sub(usize::from(body.height.saturating_sub(1)));
                    for (index, (y, file)) in (body.y..body.bottom())
                        .zip(open.files.iter().skip(first))
                        .enumerate()
                    {
                        let style = if first + index == open.selected {
                            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
                        } else {
                            cx.theme.fg(Role::Text)
                        };
                        let path = display_path(&file.path);
                        let path = file.previous.as_ref().map_or(path.clone(), |old| {
                            format!("{} → {path}", display_path(old))
                        });
                        let [staged, unstaged] = file
                            .status
                            .map(|code| if code == b' ' { '·' } else { char::from(code) });
                        buf.set_style(Rect::new(body.x, y, body.width, 1), style);
                        buf.set_stringn(
                            body.x,
                            y,
                            format!("{staged}{unstaged}  {path}"),
                            usize::from(body.width),
                            style,
                        );
                    }
                }
                Source::Session => {
                    let selected = open.selected.min(session_diffs.len().saturating_sub(1));
                    let first = selected.saturating_sub(usize::from(body.height.saturating_sub(1)));
                    for (index, (y, diff)) in (body.y..body.bottom())
                        .zip(session_diffs.iter().skip(first))
                        .enumerate()
                    {
                        let style = if first + index == selected {
                            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
                        } else {
                            cx.theme.fg(Role::Text)
                        };
                        buf.set_style(Rect::new(body.x, y, body.width, 1), style);
                        buf.set_stringn(
                            body.x,
                            y,
                            format!("±  {}", display_path(&diff.path)),
                            usize::from(body.width),
                            style,
                        );
                    }
                }
            },
            Page::Patch { text, row, col } => {
                let lines: Vec<_> = text
                    .lines()
                    .skip(usize::from(*row))
                    .take(usize::from(body.height))
                    .map(|line| {
                        let role = match line.as_bytes().first() {
                            Some(b'+') => Role::DiffAdd,
                            Some(b'-') => Role::DiffRemove,
                            Some(b'@') => Role::DiffHunk,
                            _ => Role::Text,
                        };
                        Line::styled(line, cx.theme.fg(role))
                    })
                    .collect();
                Paragraph::new(lines).scroll((0, *col)).render(body, buf);
            }
        }
    }
    let help = match (&open.source, &open.page) {
        (Source::Git, Page::Files) => {
            "Enter diff · a attach · s stage · u unstage · d discard · c commit · P push · p PR · e edit · Tab session diffs · Esc close"
        }
        (Source::Session, Page::Files) => {
            "Enter diff · a attach · e edit · Tab Git changes · Esc close"
        }
        (_, Page::Patch { .. }) => "Arrows scroll · r refresh · Esc files",
    };
    buf.set_stringn(
        inner.x,
        inner.bottom() - 1,
        help,
        usize::from(inner.width),
        cx.theme.fg(Role::TextMuted),
    );
}

fn display_path(path: &std::path::Path) -> String {
    path.to_string_lossy()
        .chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::update;
    use crate::testing::{booted, press, render};
    use std::path::PathBuf;

    fn open_review() -> (crate::app::AppState, Request) {
        let mut app = booted(100, 30);
        let effects = update(&mut app, Action::Command(Command::new("review.open")));
        let request = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Review(request) => Some(request),
                _ => None,
            })
            .expect("opening review requests Git status");
        assert!(matches!(request.query, Query::Status));
        (app, request)
    }

    fn load_files(app: &mut crate::app::AppState, id: u64) -> Vec<Change> {
        let files = vec![
            Change {
                status: *b"M ",
                path: PathBuf::from("src/main.rs"),
                previous: None,
            },
            Change {
                status: *b" M",
                path: PathBuf::from("crates/tui/src/review.rs"),
                previous: None,
            },
        ];
        update(
            app,
            Action::Review(Msg::Loaded(
                id,
                Ok(Reply::Status {
                    root: PathBuf::from("/repo"),
                    files: files.clone(),
                }),
            )),
        );
        files
    }

    #[test]
    fn opening_review_requests_git_status_and_lists_files() {
        let (mut app, request) = open_review();
        load_files(&mut app, request.id);
        let screen = render(&app);
        assert!(screen.contains("Git changes [Working tree]"));
        assert!(screen.contains("src/main.rs"));
        assert!(screen.contains("crates/tui/src/review.rs"));
    }

    #[test]
    fn enter_requests_the_selected_patch_and_escape_closes_review() {
        let (mut app, request) = open_review();
        let files = load_files(&mut app, request.id);
        let effects = press(&mut app, "enter");
        let patch_request = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Review(request) => Some(request),
                _ => None,
            })
            .expect("enter requests the selected patch");
        assert_eq!(patch_request.query, Query::Patch(files[0].clone()));

        update(
            &mut app,
            Action::Review(Msg::Loaded(
                patch_request.id,
                Ok(Reply::Patch(
                    "diff --git a/src/main.rs b/src/main.rs\n+fn main() {}\n".into(),
                )),
            )),
        );
        assert!(render(&app).contains("+fn main() {}"));
        press(&mut app, "esc");
        press(&mut app, "esc");
        assert!(!render(&app).contains("Git changes [Working tree]"));
    }

    #[test]
    fn attach_adds_the_selected_file_to_the_draft() {
        let (mut app, request) = open_review();
        load_files(&mut app, request.id);
        press(&mut app, "a");
        press(&mut app, "esc");
        assert_eq!(
            press(&mut app, "enter"),
            vec![Effect::Engine(hl_core::EngineCommand::Prompt {
                session: app.model.active.unwrap(),
                text: String::new(),
                attachments: vec![hl_core::Attachment::File(PathBuf::from(
                    "/repo/src/main.rs"
                ))],
            })]
        );
    }

    #[test]
    fn stage_unstage_and_discard_target_the_selected_file() {
        let (mut app, request) = open_review();
        let files = load_files(&mut app, request.id);
        for (key, expected) in [
            ("s", Query::Stage(files[0].path.clone())),
            ("u", Query::Unstage(files[0].path.clone())),
            ("d", Query::Discard(files[0].path.clone())),
        ] {
            let effects = press(&mut app, key);
            let request = effects
                .into_iter()
                .find_map(|effect| match effect {
                    Effect::Review(request) => Some(request),
                    _ => None,
                })
                .expect("file action requests a Git mutation");
            assert_eq!(request.query, expected);
            update(
                &mut app,
                Action::Review(Msg::Loaded(
                    request.id,
                    Ok(Reply::Status {
                        root: PathBuf::from("/repo"),
                        files: files.clone(),
                    }),
                )),
            );
        }
    }
}
