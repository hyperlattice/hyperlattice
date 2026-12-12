use crate::ids::{NodeId, NodeName, ProjectId, SessionId};
use crate::placement::{
    NodeAdvertisement, NodeIndex, PlacementDecision, PlacementOutcome, PlacementRequest,
};
use crate::session::SessionStatus;
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct GlobalSessionId {
    pub node: NodeId,
    pub session: SessionId,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct GlobalPaneId {
    pub node: NodeId,
    pub pane: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodeCapabilities {
    pub os: String,
    pub arch: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub repositories: Vec<String>,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub max_concurrency: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSessionSummary {
    pub session: SessionId,
    pub project: ProjectId,
    pub project_name: String,
    pub title: String,
    pub status: SessionStatus,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodeAccountStatus {
    pub slug: String,
    pub provider: String,
    #[serde(default)]
    pub quota_headroom_pct: Option<f32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodeLoad {
    #[serde(default)]
    pub active_turns: usize,
    #[serde(default)]
    pub sessions: usize,
    #[serde(default)]
    pub cpu_load: Option<f32>,
    #[serde(default)]
    pub memory_available_bytes: Option<u64>,
    #[serde(default)]
    pub memory_load: Option<f32>,
    #[serde(default)]
    pub provider_headroom: BTreeMap<String, f32>,
    #[serde(default)]
    pub accounts: Vec<NodeAccountStatus>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodeStatus {
    pub node: NodeId,
    pub name: NodeName,
    pub capabilities: NodeCapabilities,
    #[serde(default)]
    pub load: NodeLoad,
    #[serde(default)]
    pub online: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PtyResizePolicy {
    #[default]
    ActiveClient,
    Smallest,
    Fixed,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PlacementConstraints {
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub repositories: Vec<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub min_quota_headroom_pct: Option<f32>,
}

impl PlacementConstraints {
    pub fn parse_requirement(&mut self, raw: &str) -> Result<(), String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("placement requirement cannot be empty".into());
        }
        let (kind, value) = trimmed
            .split_once(':')
            .map(|(kind, value)| (kind.trim().to_ascii_lowercase(), value.trim()))
            .unwrap_or_else(|| ("tag".into(), trimmed));
        if value.is_empty() {
            return Err(format!("placement requirement {raw:?} has an empty value"));
        }
        let value = value.to_ascii_lowercase();
        match kind.as_str() {
            "tag" => {
                if !self.tags.iter().any(|tag| tag == &value) {
                    self.tags.push(value);
                }
            }
            "repo" | "repository" | "project" => {
                if !self.repositories.iter().any(|repo| repo == &value) {
                    self.repositories.push(value);
                }
            }
            "os" => self.os = Some(value),
            "arch" => self.arch = Some(value),
            "provider" => self.provider = Some(value),
            "account" => self.account = Some(value),
            "quota" | "min-quota" | "min_quota" => {
                let quota = value
                    .trim_end_matches('%')
                    .parse::<f32>()
                    .map_err(|_| format!("invalid quota headroom in requirement {raw:?}"))?;
                if !(0.0..=100.0).contains(&quota) {
                    return Err(format!(
                        "quota headroom in {raw:?} must be between 0 and 100"
                    ));
                }
                self.min_quota_headroom_pct = Some(quota);
            }
            other => {
                return Err(format!(
                    "unknown placement requirement kind {other:?}; expected tag, repo, os, arch, account, provider, or quota"
                ));
            }
        }
        Ok(())
    }

    pub fn placement_request(&self) -> PlacementRequest {
        PlacementRequest {
            tags: self.tags.clone(),
            repos: self.repositories.clone(),
            os: self.os.clone(),
            arch: self.arch.clone(),
            account: self.account.clone(),
            provider: self.provider.clone(),
            min_quota_headroom_pct: self.min_quota_headroom_pct,
            tie_seed: None,
            require_online: true,
        }
    }
}

impl NodeCapabilities {
    pub fn satisfies(&self, constraints: &PlacementConstraints) -> bool {
        constraints.tags.iter().all(|tag| self.tags.contains(tag))
            && constraints
                .os
                .as_ref()
                .is_none_or(|os| self.os.eq_ignore_ascii_case(os))
            && constraints
                .arch
                .as_ref()
                .is_none_or(|arch| self.arch.eq_ignore_ascii_case(arch))
            && constraints.repositories.iter().all(|repository| {
                self.repositories
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(repository))
            })
            && constraints
                .provider
                .as_ref()
                .is_none_or(|provider| self.providers.contains(provider))
    }
}

pub fn placement_score(status: &NodeStatus) -> Option<u64> {
    if !status.online {
        return None;
    }
    let maximum = status.capabilities.max_concurrency.max(1) as u64;
    let active = status.load.active_turns as u64;
    if active >= maximum {
        return None;
    }
    let concurrency = active.saturating_mul(10_000) / maximum;
    let occupancy = (status.load.sessions as u64).saturating_mul(3_000) / maximum;
    let cpu = status
        .load
        .cpu_load
        .map(|load| (load.clamp(0.0, 1.0) * 10_000.0) as u64)
        .unwrap_or(0);
    Some(concurrency.saturating_add(occupancy).saturating_add(cpu))
}

fn placement_index(
    nodes: &[NodeStatus],
    constraints: &PlacementConstraints,
    tie_seed: Option<u64>,
) -> Result<(NodeIndex, PlacementRequest), String> {
    let advertisements: Vec<NodeAdvertisement> = nodes.iter().map(Into::into).collect();
    let index = NodeIndex::build(&advertisements)?;
    let mut request = constraints.placement_request();
    request.tie_seed = tie_seed;
    Ok((index, request))
}

/// Selects a placement without formatting rejection explanations for every
/// losing node. Launch paths use this fast form; failure diagnostics can call
/// `placement_outcome_with_tie_seed` afterward.
pub fn placement_decision_with_tie_seed(
    nodes: &[NodeStatus],
    constraints: &PlacementConstraints,
    tie_seed: Option<u64>,
) -> Result<Option<PlacementDecision>, String> {
    let (index, request) = placement_index(nodes, constraints, tie_seed)?;
    Ok(index.select_decision(&request))
}

pub fn placement_outcome(
    nodes: &[NodeStatus],
    constraints: &PlacementConstraints,
) -> Result<PlacementOutcome, String> {
    placement_outcome_with_tie_seed(nodes, constraints, None)
}

pub fn placement_outcome_with_tie_seed(
    nodes: &[NodeStatus],
    constraints: &PlacementConstraints,
    tie_seed: Option<u64>,
) -> Result<PlacementOutcome, String> {
    let (index, request) = placement_index(nodes, constraints, tie_seed)?;
    Ok(index.place(&request))
}

pub fn place_node<'a>(
    nodes: &'a [NodeStatus],
    constraints: &PlacementConstraints,
) -> Option<&'a NodeStatus> {
    let outcome = placement_outcome(nodes, constraints).ok()?;
    let selected = outcome.decision?;
    nodes.iter().find(|node| node.node == selected.node)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(active_turns: usize, max_concurrency: usize, cpu_load: Option<f32>) -> NodeStatus {
        NodeStatus {
            node: NodeId::from_u128(1),
            name: NodeName::new("builder"),
            capabilities: NodeCapabilities {
                os: "linux".into(),
                arch: "x86_64".into(),
                tags: vec!["heavy".into()],
                repositories: vec!["hyperlattice".into()],
                providers: vec!["codex".into()],
                max_concurrency,
            },
            load: NodeLoad {
                active_turns,
                sessions: 0,
                cpu_load,
                memory_available_bytes: None,
                memory_load: None,
                provider_headroom: std::collections::BTreeMap::from([("codex".into(), 100.0)]),
                accounts: Vec::new(),
            },
            online: true,
        }
    }

    #[test]
    fn placement_prefers_the_least_loaded_matching_node() {
        let mut busy = node(3, 4, Some(0.2));
        busy.name = NodeName::new("busy");
        let mut idle = node(0, 4, Some(0.9));
        idle.node = NodeId::from_u128(2);
        idle.name = NodeName::new("idle");
        let constraints = PlacementConstraints {
            tags: vec!["heavy".into()],
            os: Some("linux".into()),
            arch: None,
            repositories: vec!["hyperlattice".into()],
            provider: Some("codex".into()),
            account: None,
            min_quota_headroom_pct: None,
        };
        let nodes = [busy, idle];
        let selected = place_node(&nodes, &constraints).unwrap();
        assert_eq!(selected.name.0, "idle");
    }

    #[test]
    fn fast_placement_decision_matches_the_detailed_outcome() {
        let mut first = node(0, 4, Some(0.2));
        first.name = NodeName::new("first");
        let mut second = node(0, 4, Some(0.3));
        second.node = NodeId::from_u128(2);
        second.name = NodeName::new("second");
        let nodes = [first, second];
        let constraints = PlacementConstraints::default();
        let detailed = placement_outcome_with_tie_seed(&nodes, &constraints, Some(7))
            .unwrap()
            .decision;
        let fast = placement_decision_with_tie_seed(&nodes, &constraints, Some(7)).unwrap();
        assert_eq!(fast, detailed);
    }

    #[test]
    fn placement_prefers_provider_quota_headroom() {
        let mut constrained = node(0, 4, None);
        constrained.name = NodeName::new("constrained");
        constrained
            .load
            .provider_headroom
            .insert("codex".into(), 20.0);
        let mut open = node(1, 4, None);
        open.node = NodeId::from_u128(2);
        open.name = NodeName::new("open");
        open.load.provider_headroom.insert("codex".into(), 95.0);
        let constraints = PlacementConstraints {
            provider: Some("codex".into()),
            ..PlacementConstraints::default()
        };
        let nodes = [constrained, open.clone()];
        assert_eq!(place_node(&nodes, &constraints).unwrap().name.0, "open");
        open.load.provider_headroom.clear();
        let nodes = [open];
        assert!(place_node(&nodes, &constraints).is_none());
    }

    #[test]
    fn placement_does_not_treat_unknown_system_load_as_idle() {
        let mut unknown = node(0, 4, None);
        unknown.name = NodeName::new("unknown-load");
        let mut observed_idle = node(0, 4, Some(0.2));
        observed_idle.node = NodeId::from_u128(2);
        observed_idle.name = NodeName::new("observed-idle");
        let nodes = [unknown, observed_idle];
        let selected = place_node(&nodes, &PlacementConstraints::default()).unwrap();
        assert_eq!(selected.name.0, "observed-idle");
    }

    #[test]
    fn placement_rejects_missing_constraints_and_full_nodes() {
        let mut missing = node(0, 4, None);
        missing.capabilities.tags.clear();
        let mut full = node(4, 4, None);
        full.node = NodeId::from_u128(2);
        let constraints = PlacementConstraints {
            tags: vec!["heavy".into()],
            ..PlacementConstraints::default()
        };
        assert!(place_node(&[missing, full], &constraints).is_none());
    }

    #[test]
    fn placement_respects_exact_account_and_quota_constraints() {
        let mut node = node(0, 4, None);
        node.load.accounts = vec![
            crate::NodeAccountStatus {
                slug: "codex-main".into(),
                provider: "codex".into(),
                quota_headroom_pct: Some(80.0),
            },
            crate::NodeAccountStatus {
                slug: "codex-alt".into(),
                provider: "codex".into(),
                quota_headroom_pct: Some(10.0),
            },
        ];
        let constraints = PlacementConstraints {
            account: Some("codex-alt".into()),
            min_quota_headroom_pct: Some(5.0),
            ..PlacementConstraints::default()
        };
        assert!(place_node(&[node.clone()], &constraints).is_some());
        let constraints = PlacementConstraints {
            min_quota_headroom_pct: Some(15.0),
            ..constraints
        };
        assert!(place_node(&[node], &constraints).is_none());
    }

    #[test]
    fn placement_distinguishes_unknown_usage_from_zero_headroom() {
        let mut node = node(0, 4, None);
        node.load.accounts = vec![
            crate::NodeAccountStatus {
                slug: "codex-exhausted".into(),
                provider: "codex".into(),
                quota_headroom_pct: Some(0.0),
            },
            crate::NodeAccountStatus {
                slug: "claude-unknown".into(),
                provider: "claude".into(),
                quota_headroom_pct: None,
            },
        ];

        let exact_exhausted = PlacementConstraints {
            account: Some("codex-exhausted".into()),
            ..PlacementConstraints::default()
        };
        assert!(place_node(&[node.clone()], &exact_exhausted).is_some());
        let positive_quota = PlacementConstraints {
            min_quota_headroom_pct: Some(1.0),
            ..exact_exhausted
        };
        assert!(place_node(&[node.clone()], &positive_quota).is_none());

        let unknown_provider = PlacementConstraints {
            provider: Some("claude".into()),
            ..PlacementConstraints::default()
        };
        assert!(place_node(&[node.clone()], &unknown_provider).is_some());
        let positive_quota = PlacementConstraints {
            min_quota_headroom_pct: Some(1.0),
            ..unknown_provider
        };
        assert!(place_node(&[node], &positive_quota).is_none());
    }

    #[test]
    fn placement_preserves_zero_provider_headroom() {
        let mut node = node(0, 4, None);
        node.load.provider_headroom.insert("codex".into(), 0.0);
        let provider = PlacementConstraints {
            provider: Some("codex".into()),
            ..PlacementConstraints::default()
        };
        assert!(place_node(&[node.clone()], &provider).is_some());
        let positive_quota = PlacementConstraints {
            min_quota_headroom_pct: Some(1.0),
            ..provider
        };
        assert!(place_node(&[node], &positive_quota).is_none());
    }

    #[test]
    fn placement_requires_every_repository_constraint() {
        let mut complete = node(1, 4, None);
        complete.name = NodeName::new("complete");
        complete.capabilities.repositories = vec!["hyperlattice".into(), "lensing".into()];
        let mut partial = node(0, 4, None);
        partial.node = NodeId::from_u128(2);
        partial.name = NodeName::new("partial");
        let constraints = PlacementConstraints {
            repositories: vec!["hyperlattice".into(), "lensing".into()],
            ..PlacementConstraints::default()
        };
        let nodes = [partial, complete];
        let selected = place_node(&nodes, &constraints).unwrap();
        assert_eq!(selected.name.0, "complete");
    }

    #[test]
    fn placement_requirement_parser_accepts_operator_constraints() {
        let mut constraints = PlacementConstraints::default();
        constraints.parse_requirement("tag:linux").unwrap();
        constraints.parse_requirement("repo:hyperlattice").unwrap();
        constraints.parse_requirement("repo:lensing").unwrap();
        constraints.parse_requirement("account:codex-main").unwrap();
        constraints.parse_requirement("quota:25%").unwrap();
        assert_eq!(constraints.tags, ["linux"]);
        assert_eq!(constraints.repositories, ["hyperlattice", "lensing"]);
        assert_eq!(constraints.account.as_deref(), Some("codex-main"));
        assert_eq!(constraints.min_quota_headroom_pct, Some(25.0));
    }
}
