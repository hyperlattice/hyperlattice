use super::script::{after_permission, turn_events};
use chrono::{DateTime, Duration, Utc};
use hl_core::{
    Account, AccountId, AccountSlot, AgentEvent, Capabilities, EngineEvent, Identity,
    McpServerStatus, McpState, ModeInfo, ModelInfo, Profile, Project, ProjectId, ProviderId,
    SessionConfig, SessionId, SessionMeta, SessionStatus, SlashCommand, Snapshot, StopReason,
    TokenSpend, TokenUsage, UsageState, UsageWindow,
};
use std::path::PathBuf;

pub struct Fixture {
    pub snapshot: Snapshot,
    pub histories: Vec<(SessionId, Vec<AgentEvent>)>,
    pub statuses: Vec<(SessionId, SessionStatus)>,
    pub tokens: Vec<(SessionId, TokenUsage)>,
    pub spend: Vec<(AccountId, TokenSpend)>,
    pub mcp: Vec<(AccountId, Vec<McpServerStatus>)>,
    pub waiting: SessionId,
    pub streaming: SessionId,
}

const CLAUDE_MAIN: AccountId = AccountSlot::ClaudeMain.id();
const CODEX_WORK: AccountId = AccountSlot::CodexMain.id();
const CODEX_PERSONAL: AccountId = AccountSlot::CodexAlt.id();
const DEVIN_TEAM_A: AccountId = AccountSlot::DevinMain.id();

const API: ProjectId = ProjectId::from_u128(0xB1);
const HYPERLATTICE: ProjectId = ProjectId::from_u128(0xB2);
const WEBSITE: ProjectId = ProjectId::from_u128(0xB3);

const FIX_AUTH_BUG: SessionId = SessionId::from_u128(0xC01);
const REFACTOR_DB: SessionId = SessionId::from_u128(0xC02);
const PERF_PASS: SessionId = SessionId::from_u128(0xC03);
const TUI_PLAN: SessionId = SessionId::from_u128(0xC04);
const DEPLOY_PREVIEW: SessionId = SessionId::from_u128(0xC05);
const WORKSPACE: SessionId = SessionId::from_u128(0xC06);

const WEBSITE_TITLES: [&str; 11] = [
    "landing-copy",
    "pricing-table",
    "dark-mode",
    "image-pipeline",
    "rss-feed",
    "a11y-audit",
    "search-index",
    "footer-links",
    "og-images",
    "redirects",
    "sitemap",
];

impl Fixture {
    pub fn startup_events(self) -> Vec<EngineEvent> {
        let configs: Vec<EngineEvent> = self
            .snapshot
            .sessions
            .iter()
            .map(|session| EngineEvent::SessionConfig {
                session: session.id,
                config: self
                    .snapshot
                    .capabilities
                    .iter()
                    .find(|(account, _)| *account == session.account)
                    .map(|(_, capabilities)| default_config(capabilities))
                    .unwrap_or_default(),
            })
            .collect();
        let mut snapshot = self.snapshot;
        snapshot.archive_order = snapshot
            .sessions
            .iter()
            .filter(|session| session.archived)
            .map(|session| session.id)
            .collect();
        let mut events = vec![EngineEvent::Snapshot(snapshot)];
        events.extend(configs);
        events.extend(
            self.histories
                .into_iter()
                .map(|(session, events)| EngineEvent::History {
                    session,
                    events,
                    complete: true,
                    base_seq: 0,
                    next_seq: 0,
                    cursor_hash: 0,
                    reset: true,
                    speculative_tail: false,
                    has_more: false,
                }),
        );
        events.extend(
            self.statuses
                .into_iter()
                .map(|(session, status)| EngineEvent::SessionStatus { session, status }),
        );
        events.extend(
            self.tokens
                .into_iter()
                .map(|(session, usage)| EngineEvent::TokenUsage { session, usage }),
        );
        events.extend(
            self.spend
                .into_iter()
                .map(|(account, spend)| EngineEvent::TokenSpend { account, spend }),
        );
        events.push(EngineEvent::TokenSpendComplete);
        events.extend(
            self.mcp
                .into_iter()
                .map(|(account, servers)| EngineEvent::McpStatus { account, servers }),
        );
        events
    }
}

pub fn default_config(capabilities: &Capabilities) -> SessionConfig {
    SessionConfig {
        model: capabilities.models.first().map(|model| model.id.clone()),
        effort: capabilities
            .efforts
            .get(capabilities.efforts.len() / 2)
            .cloned(),
        mode: capabilities.modes.first().map(|mode| mode.id.clone()),
        permission: capabilities
            .permission_modes
            .first()
            .map(|mode| mode.id.clone()),
        fast: false,
        usage_resume_reset: None,
    }
}

pub fn fixture(now: DateTime<Utc>) -> Fixture {
    let accounts = vec![
        account(
            CLAUDE_MAIN,
            ProviderId::Claude,
            "main",
            "Max",
            Profile::Adopted,
        ),
        account(
            CODEX_WORK,
            ProviderId::Codex,
            "work",
            "Pro",
            Profile::Isolated(PathBuf::from("accounts/codex-work")),
        ),
        account(
            CODEX_PERSONAL,
            ProviderId::Codex,
            "personal",
            "Plus",
            Profile::Isolated(PathBuf::from("accounts/codex-personal")),
        ),
        account(
            DEVIN_TEAM_A,
            ProviderId::Devin,
            "team-a",
            "Team",
            Profile::ApiKey {
                secret_ref: "devin-team-a".into(),
            },
        ),
    ];
    let projects = vec![
        project(API, "api"),
        project(HYPERLATTICE, "hyperlattice"),
        project(WEBSITE, "website"),
    ];

    let minutes = |count: i64| now - Duration::minutes(count);
    let mut sessions = vec![
        session(FIX_AUTH_BUG, CLAUDE_MAIN, API, "fix-auth-bug", minutes(2)),
        session(REFACTOR_DB, CODEX_WORK, API, "refactor-db", minutes(64)),
        session(PERF_PASS, CODEX_PERSONAL, API, "perf-pass", minutes(190)),
        session(
            TUI_PLAN,
            DEVIN_TEAM_A,
            HYPERLATTICE,
            "tui-plan",
            minutes(26 * 60),
        ),
        session(
            DEPLOY_PREVIEW,
            CLAUDE_MAIN,
            WEBSITE,
            "deploy-preview",
            minutes(49 * 60),
        ),
    ];
    let owners = [CODEX_WORK, CLAUDE_MAIN, DEVIN_TEAM_A, CODEX_PERSONAL];
    for (index, title) in (0u32..).zip(WEBSITE_TITLES) {
        sessions.push(session(
            SessionId::from_u128(0xC10 + u128::from(index)),
            owners[index as usize % owners.len()],
            WEBSITE,
            title,
            minutes(i64::from(index + 3) * 24 * 60),
        ));
    }
    sessions.push(session(
        WORKSPACE,
        CODEX_WORK,
        HYPERLATTICE,
        "Workspace",
        now,
    ));

    let window = |label: &str, used_pct: f32, resets_in: Duration| UsageWindow {
        label: label.into(),
        used_pct,
        resets_at: Some(now + resets_in),
    };
    let usage = vec![
        (
            CLAUDE_MAIN,
            UsageState::Fresh(vec![
                window("5h", 62.0, Duration::minutes(130)),
                window("7d", 21.0, Duration::hours(97)),
            ]),
        ),
        (
            CODEX_WORK,
            UsageState::Fresh(vec![
                window("5h", 40.0, Duration::minutes(205)),
                window("7d", 55.0, Duration::hours(50)),
            ]),
        ),
        (
            CODEX_PERSONAL,
            UsageState::Stale {
                windows: vec![
                    window("5h", 3.0, Duration::minutes(290)),
                    window("7d", 12.0, Duration::hours(140)),
                ],
                as_of: minutes(25),
            },
        ),
        (
            DEVIN_TEAM_A,
            UsageState::Fresh(vec![window("wk", 35.0, Duration::hours(80))]),
        ),
    ];
    let capabilities = accounts
        .iter()
        .map(|account| (account.id, capabilities(account.provider)))
        .collect();

    let mut waiting_history = vec![AgentEvent::UserMessage(
        "add retry to the token refresh".into(),
    )];
    waiting_history.extend(turn_events("add retry to the token refresh", 0));

    let mut finished_history = vec![AgentEvent::UserMessage(
        "split the db module into a reader and a writer".into(),
    )];
    finished_history.extend(turn_events("split the db module", 0));
    finished_history.extend(after_permission(true, 0));

    let mut failed_history = vec![AgentEvent::UserMessage(
        "why did the preview deploy fail".into(),
    )];
    failed_history.extend(turn_events("why did the preview deploy fail", 0));

    let histories = vec![
        (FIX_AUTH_BUG, waiting_history),
        (REFACTOR_DB, finished_history),
        (
            PERF_PASS,
            vec![AgentEvent::UserMessage(
                "profile the request path and remove the slow allocations".into(),
            )],
        ),
        (
            TUI_PLAN,
            vec![
                AgentEvent::UserMessage("draft the plan for the terminal UI".into()),
                AgentEvent::TextDelta(
                    "The plan has ten phases. Phase 0 settles the protocol questions and Phase 1 builds the base skeleton against a fake engine.".into(),
                ),
                AgentEvent::TurnEnded(StopReason::EndTurn),
                AgentEvent::UserMessage("Show me a LaTeX rendering test.".into()),
                AgentEvent::TextDelta(
                    "Inline math: $\\alpha_i^2$, $e^{-x}$ and $x \\in \\mathbb{R}$.\n\nMass–energy equivalence:\n\n$$E = mc^2$$\n\nStandard deviation:\n\n$$\\sigma = \\sqrt{\\frac{1}{N} \\sum_{i=1}^{N} (x_i - \\mu)^2}$$\n\nPrices like $5/$10 stay as typed.".into(),
                ),
                AgentEvent::TurnEnded(StopReason::EndTurn),
                AgentEvent::UserMessage("Draw the model pipeline.".into()),
                AgentEvent::TextDelta(
                    "```mermaid\nflowchart LR\n    A[Input] --> B[Model]\n    B --> C[Output]\n```\n\n```mermaid\nflowchart TD\n    C[Output] --> D{Good?}\n    D -->|yes| E[Ship]\n    D -->|no| B[Model]\n```".into(),
                ),
                AgentEvent::TurnEnded(StopReason::EndTurn),
            ],
        ),
        (DEPLOY_PREVIEW, failed_history),
    ];

    let tokens = vec![
        (
            FIX_AUTH_BUG,
            TokenUsage {
                input_tokens: 18_400,
                output_tokens: 2_150,
                cache_read_tokens: 42_000,
                cache_write_tokens: 3_600,
                reasoning_tokens: Some(850),
                context_window: 200_000,
                cost_usd: Some(0.18),
            },
        ),
        (
            REFACTOR_DB,
            TokenUsage {
                input_tokens: 24_100,
                output_tokens: 4_800,
                cache_read_tokens: 68_000,
                cache_write_tokens: 5_200,
                reasoning_tokens: Some(1_900),
                context_window: 200_000,
                cost_usd: Some(0.31),
            },
        ),
        (
            TUI_PLAN,
            TokenUsage {
                input_tokens: 6_200,
                output_tokens: 1_100,
                cache_read_tokens: 8_400,
                cache_write_tokens: 0,
                reasoning_tokens: None,
                context_window: 200_000,
                cost_usd: Some(0.05),
            },
        ),
    ];
    let mcp = vec![
        (
            CLAUDE_MAIN,
            vec![
                McpServerStatus {
                    name: "github".into(),
                    transport: "stdio".into(),
                    state: McpState::Connected,
                    tools: vec![
                        "list_pull_requests".into(),
                        "get_issue".into(),
                        "create_comment".into(),
                    ],
                },
                McpServerStatus {
                    name: "postgres".into(),
                    transport: "http".into(),
                    state: McpState::NeedsAuth,
                    tools: vec!["query".into(), "list_tables".into()],
                },
            ],
        ),
        (
            CODEX_WORK,
            vec![McpServerStatus {
                name: "filesystem".into(),
                transport: "stdio".into(),
                state: McpState::Connected,
                tools: vec!["read_file".into(), "search_files".into()],
            }],
        ),
    ];

    Fixture {
        snapshot: Snapshot {
            accounts,
            projects,
            sessions,
            usage,
            capabilities,
            turn_queues: Vec::new(),
            workspace: None,
            configs: Vec::new(),
            archive_order: Vec::new(),
        },
        histories,
        spend: vec![
            (
                CLAUDE_MAIN,
                TokenSpend {
                    five_hours: 1_840_000,
                    week: 21_300_000,
                    reasoning_five_hours: 310_000,
                    reasoning_week: 3_900_000,
                },
            ),
            (
                CODEX_WORK,
                TokenSpend {
                    five_hours: 612_000,
                    week: 38_900_000,
                    reasoning_five_hours: 88_000,
                    reasoning_week: 5_200_000,
                },
            ),
            (
                CODEX_PERSONAL,
                TokenSpend {
                    five_hours: 0,
                    week: 2_450_000,
                    reasoning_five_hours: 0,
                    reasoning_week: 410_000,
                },
            ),
        ],
        statuses: vec![
            (FIX_AUTH_BUG, SessionStatus::WaitingPermission),
            (DEPLOY_PREVIEW, SessionStatus::Failed),
        ],
        tokens,
        mcp,
        waiting: FIX_AUTH_BUG,
        streaming: PERF_PASS,
    }
}

fn account(
    id: AccountId,
    provider: ProviderId,
    label: &str,
    plan: &str,
    profile: Profile,
) -> Account {
    Account {
        id,
        provider,
        label: label.into(),
        identity: Some(Identity {
            email: format!("{label}@example.com"),
            plan: Some(plan.into()),
        }),
        profile,
        login: provider.login_methods().to_vec(),
        removable: false,
    }
}

fn project(id: ProjectId, name: &str) -> Project {
    Project {
        id,
        root: PathBuf::from(format!("/home/dev/code/{name}")),
        name: name.into(),
    }
}

fn session(
    id: SessionId,
    account: AccountId,
    project: ProjectId,
    title: &str,
    updated_at: DateTime<Utc>,
) -> SessionMeta {
    let name = match project {
        API => "api",
        HYPERLATTICE => "hyperlattice",
        _ => "website",
    };
    SessionMeta {
        id,
        account,
        project,
        title: title.into(),
        cwd: PathBuf::from(format!("/home/dev/code/{name}")),
        branch: Some("main".into()),
        updated_at,
        archived: false,
        worktree: false,
        parent: None,
    }
}

fn capabilities(provider: ProviderId) -> Capabilities {
    let models = |names: &[&str]| {
        names
            .iter()
            .map(|name| ModelInfo {
                id: name.to_string(),
                label: name.to_string(),
                efforts: Vec::new(),
            })
            .collect()
    };
    let modes = |names: &[&str]| {
        names
            .iter()
            .map(|name| ModeInfo {
                id: name.to_string(),
                label: name.to_string(),
            })
            .collect()
    };
    let commands = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(name, description)| SlashCommand {
                name: name.to_string(),
                description: description.to_string(),
            })
            .collect()
    };
    let efforts = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
    match provider {
        ProviderId::Claude => Capabilities {
            fork: true,
            revert: true,
            steer: true,
            compact: true,
            review: true,
            images: true,
            mentions: true,
            subagents: true,
            stop_subagents: true,
            mcp_status: true,
            session_list: true,
            models: models(&["claude-large", "claude-medium", "claude-small"]),
            modes: modes(&["build", "plan"]),
            permission_modes: modes(&["ask", "accept-edits", "bypass"]),
            efforts: efforts(&["low", "medium", "high"]),
            slash_commands: commands(&[
                ("compact", "Summarize the conversation to free context"),
                ("review", "Review the current changes"),
                ("context", "Show context usage"),
                ("mcp", "Show MCP server status"),
                ("insights", "Show provider session insights"),
            ]),
            ..Capabilities::default()
        },
        ProviderId::Codex => Capabilities {
            fork: true,
            revert: true,
            steer: true,
            compact: true,
            review: true,
            goals: true,
            images: true,
            mentions: true,
            subagents: true,
            stop_subagents: true,
            mcp_status: true,
            in_app_login: true,
            session_list: true,
            models: vec![
                ModelInfo {
                    id: "codex-large".into(),
                    label: "codex-large".into(),
                    efforts: efforts(&["low", "medium", "high"]),
                },
                ModelInfo {
                    id: "codex-small".into(),
                    label: "codex-small".into(),
                    efforts: efforts(&["low", "medium"]),
                },
            ],
            modes: modes(&["build", "plan"]),
            permission_modes: modes(&["read-only", "auto", "full-access"]),
            efforts: efforts(&["low", "medium", "high", "xhigh"]),
            slash_commands: commands(&[
                ("compact", "Summarize the conversation to free context"),
                ("review", "Review the current changes"),
                ("diff", "Show the changes in this session"),
                ("status", "Show session and account status"),
                ("insights", "Show provider session insights"),
            ]),
        },
        ProviderId::Devin => Capabilities {
            images: true,
            mentions: true,
            subagents: true,
            stop_subagents: true,
            session_list: true,
            models: models(&["devin-adaptive", "devin-fast"]),
            modes: modes(&["build", "plan"]),
            permission_modes: modes(&["ask", "accept-edits"]),
            slash_commands: commands(&[("session-stats", "Show statistics for this session")]),
            ..Capabilities::default()
        },
        ProviderId::Cursor => Capabilities {
            images: true,
            mentions: true,
            mcp_status: true,
            session_list: true,
            modes: modes(&["agent", "plan", "ask"]),
            permission_modes: modes(&["ask", "accept-edits", "bypass"]),
            ..Capabilities::default()
        },
    }
}
