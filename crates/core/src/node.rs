use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! string_node_id {
    ($name:ident) => {
        #[derive(
            Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
        )]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

string_node_id!(NodeId);
string_node_id!(NodeName);

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum NodeSource {
    Static,
    Tailscale,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodeCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
}

impl NodeCapabilities {
    pub fn merge(&mut self, other: &Self) {
        if self.os.is_none() {
            self.os = other.os.clone();
        }
        if self.arch.is_none() {
            self.arch = other.arch.clone();
        }
        merge_strings(&mut self.tags, &other.tags);
        merge_strings(&mut self.repos, &other.repos);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodeRecord {
    pub id: NodeId,
    pub name: NodeName,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub capabilities: NodeCapabilities,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<NodeSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online: Option<bool>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub local: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<DateTime<Utc>>,
}

impl NodeRecord {
    pub fn new(id: NodeId, name: NodeName, source: NodeSource) -> Self {
        Self {
            id,
            name,
            addresses: Vec::new(),
            dns_name: None,
            endpoint: None,
            capabilities: NodeCapabilities::default(),
            sources: vec![source],
            online: None,
            local: false,
            last_seen: None,
        }
    }

    pub fn configured(&self) -> bool {
        self.sources.contains(&NodeSource::Static)
    }

    pub fn merge(&mut self, other: &Self) {
        merge_strings(&mut self.addresses, &other.addresses);
        if self.dns_name.is_none() {
            self.dns_name = other.dns_name.clone();
        }
        if self.endpoint.is_none() {
            self.endpoint = other.endpoint.clone();
        }
        self.capabilities.merge(&other.capabilities);
        for source in &other.sources {
            if !self.sources.contains(source) {
                self.sources.push(*source);
            }
        }
        self.sources.sort_unstable();
        if self.online.is_none() {
            self.online = other.online;
        }
        self.local |= other.local;
        if self
            .last_seen
            .is_none_or(|seen| other.last_seen.is_some_and(|new| new > seen))
        {
            self.last_seen = other.last_seen;
        }
    }
}

pub fn valid_node_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn merge_strings(target: &mut Vec<String>, incoming: &[String]) {
    for value in incoming {
        if !target.contains(value) {
            target.push(value.clone());
        }
    }
    target.sort_unstable();
    target.dedup();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_records_merge_sources_capabilities_and_addresses() {
        let mut configured = NodeRecord::new(
            NodeId::new("static:builder"),
            NodeName::new("builder"),
            NodeSource::Static,
        );
        configured.endpoint = Some("ssh://builder".into());
        configured.capabilities.tags = vec!["gpu".into()];

        let mut discovered = NodeRecord::new(
            NodeId::new("nodekey:abc"),
            NodeName::new("builder"),
            NodeSource::Tailscale,
        );
        discovered.addresses = vec!["100.64.0.2".into()];
        discovered.capabilities.os = Some("linux".into());
        discovered.capabilities.tags = vec!["gpu".into(), "linux".into()];
        discovered.online = Some(true);

        configured.merge(&discovered);
        assert_eq!(
            configured.sources,
            vec![NodeSource::Static, NodeSource::Tailscale]
        );
        assert_eq!(configured.addresses, vec!["100.64.0.2"]);
        assert_eq!(configured.capabilities.tags, vec!["gpu", "linux"]);
        assert_eq!(configured.capabilities.os.as_deref(), Some("linux"));
        assert_eq!(configured.online, Some(true));
        assert!(configured.configured());
    }

    #[test]
    fn node_name_validation_matches_host_label_limits() {
        assert!(valid_node_name("workbox-2"));
        assert!(valid_node_name("builder_01.example"));
        assert!(!valid_node_name(""));
        assert!(!valid_node_name("two words"));
        assert!(!valid_node_name(&"x".repeat(65)));
    }
}
