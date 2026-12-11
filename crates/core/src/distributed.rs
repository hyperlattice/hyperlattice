use crate::ids::{NodeId, NodeName, ProjectId, SessionId};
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
    pub provider_headroom: BTreeMap<String, f32>,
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlacementConstraints {
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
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
            && constraints.repository.as_ref().is_none_or(|repository| {
                self.repositories
                    .iter()
                    .any(|candidate| candidate == repository)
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

pub fn place_node<'a>(
    nodes: &'a [NodeStatus],
    constraints: &PlacementConstraints,
) -> Option<&'a NodeStatus> {
    nodes
        .iter()
        .filter(|node| node.capabilities.satisfies(constraints))
        .filter_map(|node| {
            let mut score = placement_score(node)?;
            if let Some(provider) = constraints.provider.as_deref() {
                let headroom = node
                    .load
                    .provider_headroom
                    .get(provider)
                    .copied()
                    .unwrap_or(0.0);
                if headroom <= 0.0 {
                    return None;
                }
                score = score.saturating_add(((100.0 - headroom).clamp(0.0, 100.0) * 100.0) as u64);
            }
            Some((score, node))
        })
        .min_by_key(|(score, _)| *score)
        .map(|(_, node)| node)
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
                provider_headroom: std::collections::BTreeMap::from([("codex".into(), 100.0)]),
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
            repository: Some("hyperlattice".into()),
            provider: Some("codex".into()),
        };
        let nodes = [busy, idle];
        let selected = place_node(&nodes, &constraints).unwrap();
        assert_eq!(selected.name.0, "idle");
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
}
