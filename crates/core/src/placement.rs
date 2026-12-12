use crate::{NodeId, NodeStatus, SharedText, UsageState, UsageWindow};
use chrono::{DateTime, Utc};
use hashbrown::{HashMap, HashSet};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::{Arc, RwLock};

fn default_true() -> bool {
    true
}

fn default_max_concurrency() -> u32 {
    1
}

fn is_normalized_atom(value: &str) -> bool {
    value.trim() == value && !value.bytes().any(|byte| byte.is_ascii_uppercase())
}

fn normalize(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

fn normalize_into(value: &str, output: &mut String) {
    output.clear();
    output.push_str(value.trim());
    output.make_ascii_lowercase();
}

/// A signed-in agent account advertised by a node, optionally with its latest
/// quota state. CPU and memory load values throughout this module are normalized
/// ratios in the range `0.0..=1.0`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeAccountCapability {
    pub slug: String,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageState>,
}

/// Capability and load advertisement used for constraint-based placement.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeAdvertisement {
    pub id: NodeId,
    pub name: String,
    #[serde(default = "default_true")]
    pub online: bool,
    pub os: String,
    pub arch: String,
    #[serde(default)]
    pub tags: BTreeSet<String>,
    #[serde(default)]
    pub repos: BTreeSet<String>,
    #[serde(default)]
    pub accounts: Vec<NodeAccountCapability>,
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: u32,
    #[serde(default)]
    pub active_turns: u32,
    #[serde(default)]
    pub cpu_load: f32,
    #[serde(default)]
    pub memory_load: f32,
    #[serde(default = "Utc::now")]
    pub observed_at: DateTime<Utc>,
}

impl NodeAdvertisement {
    pub fn local(name: impl Into<String>) -> Self {
        Self {
            id: NodeId::random(),
            name: name.into(),
            online: true,
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            tags: BTreeSet::new(),
            repos: BTreeSet::new(),
            accounts: Vec::new(),
            max_concurrency: 1,
            active_turns: 0,
            cpu_load: 0.0,
            memory_load: 0.0,
            observed_at: Utc::now(),
        }
    }
}

impl From<&NodeStatus> for NodeAdvertisement {
    fn from(status: &NodeStatus) -> Self {
        let mut accounts = Vec::new();
        if status.load.accounts.is_empty() {
            for (provider, headroom) in &status.load.provider_headroom {
                accounts.push(NodeAccountCapability {
                    slug: provider.clone(),
                    provider: provider.clone(),
                    usage: (*headroom > 0.0).then(|| usage_for_headroom(*headroom)),
                });
            }
        } else {
            for account in &status.load.accounts {
                accounts.push(NodeAccountCapability {
                    slug: account.slug.clone(),
                    provider: account.provider.clone(),
                    usage: account.quota_headroom_pct.map(usage_for_headroom),
                });
            }
        }
        Self {
            id: status.node,
            name: status.name.to_string(),
            online: status.online,
            os: status.capabilities.os.clone(),
            arch: status.capabilities.arch.clone(),
            tags: status.capabilities.tags.iter().cloned().collect(),
            repos: status.capabilities.repositories.iter().cloned().collect(),
            accounts,
            max_concurrency: status
                .capabilities
                .max_concurrency
                .clamp(1, u32::MAX as usize) as u32,
            active_turns: status.load.active_turns.min(u32::MAX as usize) as u32,
            cpu_load: status.load.cpu_load.unwrap_or(0.0),
            memory_load: status.load.memory_load.unwrap_or(0.0),
            observed_at: Utc::now(),
        }
    }
}

fn usage_for_headroom(headroom: f32) -> UsageState {
    UsageState::Fresh(vec![UsageWindow {
        label: "advertised".into(),
        used_pct: (100.0 - headroom).clamp(0.0, 100.0),
        resets_at: None,
    }])
}

/// Hard placement constraints. Values are matched case-insensitively after
/// trimming whitespace.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlacementRequest {
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub repos: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_quota_headroom_pct: Option<f32>,
    #[serde(default = "default_true")]
    pub require_online: bool,
}

impl Default for PlacementRequest {
    fn default() -> Self {
        Self {
            tags: Vec::new(),
            repos: Vec::new(),
            os: None,
            arch: None,
            account: None,
            provider: None,
            min_quota_headroom_pct: None,
            require_online: true,
        }
    }
}

impl PlacementRequest {
    /// Parses constraints in the operator-facing form `tag:value`,
    /// `repo:value`, `os:value`, `arch:value`, `account:value`,
    /// `provider:value`, or `quota:value`. A bare value is treated as a tag.
    pub fn parse_requirement(&mut self, raw: &str) -> Result<(), String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err("placement requirement cannot be empty".into());
        }
        let (kind, value) = raw
            .split_once(':')
            .map_or(("tag", raw), |(kind, value)| (kind.trim(), value.trim()));
        if value.is_empty() {
            return Err(format!("placement requirement {raw:?} has an empty value"));
        }
        let value = normalize(value);
        match kind.to_ascii_lowercase().as_str() {
            "tag" => self.tags.push(value),
            "repo" | "repository" => self.repos.push(value),
            "os" => self.os = Some(value),
            "arch" | "architecture" => self.arch = Some(value),
            "account" => self.account = Some(value),
            "provider" => self.provider = Some(value),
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
        self.dedupe();
        Ok(())
    }

    fn is_normalized(&self) -> bool {
        self.tags.iter().all(|value| is_normalized_atom(value))
            && self.repos.iter().all(|value| is_normalized_atom(value))
            && self.os.as_deref().is_none_or(is_normalized_atom)
            && self.arch.as_deref().is_none_or(is_normalized_atom)
            && self.account.as_deref().is_none_or(is_normalized_atom)
            && self.provider.as_deref().is_none_or(is_normalized_atom)
    }

    pub fn dedupe(&mut self) {
        self.tags = self
            .tags
            .iter()
            .map(|value| normalize(value))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.repos = self
            .repos
            .iter()
            .map(|value| normalize(value))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.os = self.os.as_deref().map(normalize);
        self.arch = self.arch.as_deref().map(normalize);
        self.account = self.account.as_deref().map(normalize);
        self.provider = self.provider.as_deref().map(normalize);
    }

    pub fn constraint_labels(&self) -> Vec<String> {
        let mut labels = Vec::new();
        labels.extend(self.tags.iter().map(|value| format!("tag:{value}")));
        labels.extend(self.repos.iter().map(|value| format!("repo:{value}")));
        if let Some(value) = &self.os {
            labels.push(format!("os:{value}"));
        }
        if let Some(value) = &self.arch {
            labels.push(format!("arch:{value}"));
        }
        if let Some(value) = &self.account {
            labels.push(format!("account:{value}"));
        }
        if let Some(value) = &self.provider {
            labels.push(format!("provider:{value}"));
        }
        if let Some(value) = self.min_quota_headroom_pct {
            labels.push(format!("quota:{value:.0}"));
        }
        labels
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlacementScore {
    pub quota_headroom_pct: Option<f32>,
    pub concurrency_ratio: f32,
    pub cpu_load: f32,
    pub memory_load: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlacementDecision {
    pub node: NodeId,
    pub node_name: String,
    pub score: PlacementScore,
    pub matched_constraints: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRejection {
    pub node_name: String,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlacementOutcome {
    pub decision: Option<PlacementDecision>,
    pub nodes_total: usize,
    pub nodes_rejected: usize,
    pub rejections: Vec<NodeRejection>,
}

/// Persisted orchestration placement metadata. This records the scheduler's
/// decision without embedding machine-local paths or credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkerPlacement {
    pub node: SharedText,
    #[serde(default)]
    pub automatic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<SharedText>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constraints: Vec<SharedText>,
}

#[derive(Clone, Debug, Default)]
struct Bitset {
    words: Vec<u64>,
}

impl Bitset {
    fn new(bits: usize) -> Self {
        Self {
            words: vec![0; bits.div_ceil(64)],
        }
    }

    fn insert(&mut self, bit: usize) {
        if let Some(word) = self.words.get_mut(bit / 64) {
            *word |= 1_u64 << (bit % 64);
        }
    }

    #[inline]
    fn contains(&self, bit: usize) -> bool {
        self.words
            .get(bit / 64)
            .is_some_and(|word| word & (1_u64 << (bit % 64)) != 0)
    }

    fn len(&self) -> usize {
        self.words
            .iter()
            .map(|word| word.count_ones() as usize)
            .sum()
    }

    fn ones(&self) -> BitsetOnes<'_> {
        BitsetOnes {
            words: &self.words,
            word_index: 0,
            remaining: 0,
            remaining_base: 0,
        }
    }
}

struct BitsetOnes<'a> {
    words: &'a [u64],
    word_index: usize,
    remaining: u64,
    remaining_base: usize,
}

impl Iterator for BitsetOnes<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.remaining != 0 {
                let bit = self.remaining.trailing_zeros() as usize;
                self.remaining &= self.remaining - 1;
                return Some(self.remaining_base + bit);
            }
            if self.word_index >= self.words.len() {
                return None;
            }
            self.remaining = self.words[self.word_index];
            self.remaining_base = self.word_index * 64;
            self.word_index += 1;
        }
    }
}

#[derive(Clone, Debug)]
enum CandidateSet {
    Sparse(Vec<u32>),
    Dense(Bitset),
}

enum CandidateSetOnes<'a> {
    Sparse(std::iter::Copied<std::slice::Iter<'a, u32>>),
    Dense(BitsetOnes<'a>),
}

impl Iterator for CandidateSetOnes<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Sparse(iter) => iter.next().map(|index| index as usize),
            Self::Dense(iter) => iter.next(),
        }
    }
}

impl CandidateSet {
    fn new(bits: usize) -> Self {
        let _ = bits;
        Self::Sparse(Vec::new())
    }

    fn insert(&mut self, bit: usize, capacity: usize) {
        match self {
            Self::Sparse(indices) => {
                if indices.last().is_none_or(|last| (*last as usize) < bit) {
                    indices.push(bit as u32);
                } else if let Err(position) = indices.binary_search(&(bit as u32)) {
                    indices.insert(position, bit as u32);
                }
                let dense_bytes = capacity.div_ceil(64) * 8;
                if indices.len() * 4 > dense_bytes {
                    let mut dense = Bitset::new(capacity);
                    for index in indices.drain(..) {
                        dense.insert(index as usize);
                    }
                    *self = Self::Dense(dense);
                }
            }
            Self::Dense(set) => set.insert(bit),
        }
    }

    #[inline]
    fn contains(&self, bit: usize) -> bool {
        match self {
            Self::Sparse(indices) => indices.binary_search(&(bit as u32)).is_ok(),
            Self::Dense(set) => set.contains(bit),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Sparse(indices) => indices.len(),
            Self::Dense(set) => set.len(),
        }
    }

    fn ones(&self) -> CandidateSetOnes<'_> {
        match self {
            Self::Sparse(indices) => CandidateSetOnes::Sparse(indices.iter().copied()),
            Self::Dense(set) => CandidateSetOnes::Dense(set.ones()),
        }
    }

    fn memory(&self) -> usize {
        match self {
            Self::Sparse(indices) => indices.capacity() * 4,
            Self::Dense(set) => set.words.len() * 8,
        }
    }
}

struct Interner {
    ids: HashMap<Arc<str>, u32>,
    values: Vec<Arc<str>>,
}

impl Interner {
    fn intern(&mut self, value: &str) -> u32 {
        if let Some(id) = self.ids.get(value) {
            return *id;
        }
        let value: Arc<str> = Arc::from(value);
        let id = self.values.len() as u32;
        self.values.push(Arc::clone(&value));
        self.ids.insert(value, id);
        id
    }

    fn lookup(&self, value: &str) -> Option<u32> {
        self.ids.get(value).copied()
    }

    fn value(&self, id: u32) -> &str {
        self.values
            .get(id as usize)
            .map(|value| &**value)
            .unwrap_or("")
    }

    fn memory_estimate(&self) -> usize {
        self.ids.len() * (std::mem::size_of::<Arc<str>>() + std::mem::size_of::<u32>() + 8)
            + self.values.capacity() * std::mem::size_of::<Arc<str>>()
            + self.values.iter().map(|value| value.len()).sum::<usize>()
    }
}

impl Default for Interner {
    fn default() -> Self {
        Self {
            ids: HashMap::new(),
            values: Vec::new(),
        }
    }
}

const UNKNOWN_QUOTA_BITS: u32 = u32::MAX;

#[derive(Clone)]
struct CompactAccount {
    slug: u32,
    provider: u32,
    quota_headroom_bits: u32,
    usable: bool,
}

impl CompactAccount {
    fn new(slug: u32, provider: u32, quota_headroom_pct: Option<f32>, usable: bool) -> Self {
        Self {
            slug,
            provider,
            quota_headroom_bits: quota_headroom_pct.map_or(UNKNOWN_QUOTA_BITS, f32::to_bits),
            usable,
        }
    }

    fn quota_headroom_pct(&self) -> Option<f32> {
        (self.quota_headroom_bits != UNKNOWN_QUOTA_BITS)
            .then(|| f32::from_bits(self.quota_headroom_bits))
    }
}

struct CompactNode {
    id: NodeId,
    name_start: u32,
    name_len: u16,
    online: bool,
    os: u16,
    arch: u16,
    account_start: u32,
    account_len: u16,
    max_concurrency: u16,
    active_turns: u16,
    cpu_load: u16,
    memory_load: u16,
}

impl CompactNode {
    fn concurrency_ratio(&self) -> f32 {
        f32::from(self.active_turns) / f32::from(self.max_concurrency.max(1))
    }
}

fn compact_accounts<'a>(
    accounts: &'a [CompactAccount],
    node: &CompactNode,
) -> &'a [CompactAccount] {
    let start = node.account_start as usize;
    let end = start + node.account_len as usize;
    accounts.get(start..end).unwrap_or(&[])
}

fn best_quota(
    accounts: &[CompactAccount],
    node: &CompactNode,
    account: Option<u32>,
    provider: Option<u32>,
) -> Option<f32> {
    compact_accounts(accounts, node)
        .iter()
        .filter(|entry| entry.usable)
        .filter(|entry| account.is_none_or(|wanted| entry.slug == wanted))
        .filter(|entry| provider.is_none_or(|wanted| entry.provider == wanted))
        .filter_map(CompactAccount::quota_headroom_pct)
        .max_by(f32::total_cmp)
}

fn has_account(
    accounts: &[CompactAccount],
    node: &CompactNode,
    account: Option<u32>,
    provider: Option<u32>,
) -> bool {
    compact_accounts(accounts, node).iter().any(|entry| {
        entry.usable
            && account.is_none_or(|wanted| entry.slug == wanted)
            && provider.is_none_or(|wanted| entry.provider == wanted)
    })
}

fn compact_load(load: f32) -> u16 {
    (load.clamp(0.0, 1.0) * 65_535.0).round() as u16
}

fn expanded_load(load: u16) -> f32 {
    f32::from(load) / 65_535.0
}

fn account_provider_key(account: u32, provider: u32) -> u64 {
    (u64::from(account) << 32) | u64::from(provider)
}

fn usage_headroom(usage: Option<&UsageState>) -> Option<f32> {
    let state = usage?;
    let windows = state.windows();
    if windows.is_empty() {
        return match state {
            UsageState::SignedOut => Some(0.0),
            UsageState::Unavailable(_) | UsageState::Fresh(_) | UsageState::Stale { .. } => None,
        };
    }
    Some(
        windows
            .iter()
            .map(|window| (100.0 - window.used_pct).clamp(0.0, 100.0))
            .min_by(f32::total_cmp)
            .unwrap_or(0.0),
    )
}

fn usage_usable(usage: Option<&UsageState>) -> bool {
    !matches!(usage, Some(UsageState::SignedOut))
}

fn ordered_candidates(
    nodes: &[CompactNode],
    account_data: &[CompactAccount],
    candidates: Vec<u32>,
    account: Option<u32>,
    provider: Option<u32>,
    static_rank: &[u32],
) -> Vec<u32> {
    let mut scored = candidates
        .into_iter()
        .map(|index| {
            (
                index,
                best_quota(account_data, &nodes[index as usize], account, provider).unwrap_or(-1.0),
            )
        })
        .collect::<Vec<_>>();
    scored.sort_unstable_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| static_rank[left.0 as usize].cmp(&static_rank[right.0 as usize]))
    });
    scored.into_iter().map(|(index, _)| index).collect()
}

fn compact_name<'a>(names: &'a str, node: &CompactNode) -> &'a str {
    let start = node.name_start as usize;
    &names[start..start + usize::from(node.name_len)]
}

fn static_order(nodes: &[CompactNode], names: &str) -> Vec<u32> {
    let mut scored = (0..nodes.len() as u32)
        .map(|index| {
            let node = &nodes[index as usize];
            (
                index,
                node.concurrency_ratio(),
                node.cpu_load,
                node.memory_load,
            )
        })
        .collect::<Vec<_>>();
    scored.sort_unstable_by(|left, right| {
        left.1
            .total_cmp(&right.1)
            .then_with(|| left.2.cmp(&right.2))
            .then_with(|| left.3.cmp(&right.3))
            .then_with(|| {
                compact_name(names, &nodes[left.0 as usize])
                    .cmp(compact_name(names, &nodes[right.0 as usize]))
            })
    });
    scored.into_iter().map(|(index, ..)| index).collect()
}

fn cached_order<K>(
    cache: &RwLock<HashMap<K, Arc<Vec<u32>>>>,
    key: K,
    build: impl FnOnce() -> Vec<u32>,
) -> Option<Arc<Vec<u32>>>
where
    K: Copy + Eq + std::hash::Hash,
{
    if let Some(order) = cache.read().ok()?.get(&key).cloned() {
        return Some(order);
    }
    let built = Arc::new(build());
    let mut cache = cache.write().ok()?;
    Some(
        cache
            .entry(key)
            .or_insert_with(|| Arc::clone(&built))
            .clone(),
    )
}

/// Compact indexed placement scheduler. Construction interns repeated capability
/// strings once, while the hot `select` path performs only bitset lookups and
/// scans the most selective matching candidate set.
pub struct NodeIndex {
    nodes: Vec<CompactNode>,
    names: String,
    interner: Interner,
    account_data: Vec<CompactAccount>,
    all: CandidateSet,
    tags: HashMap<u32, CandidateSet>,
    repos: HashMap<u32, CandidateSet>,
    os: HashMap<u32, CandidateSet>,
    arch: HashMap<u32, CandidateSet>,
    accounts: HashMap<u32, CandidateSet>,
    providers: HashMap<u32, CandidateSet>,
    base_order: Arc<Vec<u32>>,
    static_rank: Vec<u32>,
    account_orders: RwLock<HashMap<u32, Arc<Vec<u32>>>>,
    provider_orders: RwLock<HashMap<u32, Arc<Vec<u32>>>>,
    account_provider_orders: RwLock<HashMap<u64, Arc<Vec<u32>>>>,
}

impl NodeIndex {
    pub fn build(advertisements: &[NodeAdvertisement]) -> Result<Self, String> {
        let len = advertisements.len();
        let mut normalized = String::new();
        let mut names = HashSet::new();
        let mut name_blob = String::new();
        let mut interner = Interner::default();
        let mut account_data = Vec::new();
        let mut nodes = Vec::with_capacity(len);
        let mut all = CandidateSet::new(len);
        let mut tags = HashMap::<u32, CandidateSet>::new();
        let mut repos = HashMap::<u32, CandidateSet>::new();
        let mut os = HashMap::<u32, CandidateSet>::new();
        let mut arch = HashMap::<u32, CandidateSet>::new();
        let mut accounts = HashMap::<u32, CandidateSet>::new();
        let mut providers = HashMap::<u32, CandidateSet>::new();
        let mut account_provider_pairs = BTreeSet::<u64>::new();

        for (index, node) in advertisements.iter().enumerate() {
            if node.name.trim().is_empty() {
                return Err("node name cannot be empty".into());
            }
            if node.max_concurrency == 0 {
                return Err(format!("node {:?} has zero max_concurrency", node.name));
            }
            if node.max_concurrency > u32::from(u16::MAX) || node.active_turns > u32::from(u16::MAX)
            {
                return Err(format!(
                    "node {:?} concurrency exceeds the supported limit of {}",
                    node.name,
                    u16::MAX
                ));
            }
            if node.accounts.len() > usize::from(u16::MAX) {
                return Err(format!(
                    "node {:?} account count exceeds the supported limit of {}",
                    node.name,
                    u16::MAX
                ));
            }
            normalize_into(&node.name, &mut normalized);
            if names.contains(normalized.as_str()) {
                return Err(format!("duplicate node name {:?}", node.name));
            }
            if normalized.len() > usize::from(u16::MAX) {
                return Err(format!("node {:?} name is too long", node.name));
            }
            let name_start = u32::try_from(name_blob.len())
                .map_err(|_| "node names exceed the supported index size".to_owned())?;
            let name_len = normalized.len() as u16;
            names.insert(normalized.clone());
            name_blob.push_str(&normalized);
            all.insert(index, len);
            normalize_into(&node.os, &mut normalized);
            let os_key = interner.intern(&normalized);
            normalize_into(&node.arch, &mut normalized);
            let arch_key = interner.intern(&normalized);
            if os_key > u32::from(u16::MAX) || arch_key > u32::from(u16::MAX) {
                return Err(
                    "operating system and architecture diversity exceeds the supported limit"
                        .into(),
                );
            }
            os.entry(os_key)
                .or_insert_with(|| CandidateSet::new(len))
                .insert(index, len);
            arch.entry(arch_key)
                .or_insert_with(|| CandidateSet::new(len))
                .insert(index, len);
            for tag in &node.tags {
                normalize_into(tag, &mut normalized);
                let key = interner.intern(&normalized);
                tags.entry(key)
                    .or_insert_with(|| CandidateSet::new(len))
                    .insert(index, len);
            }
            for repo in &node.repos {
                normalize_into(repo, &mut normalized);
                let key = interner.intern(&normalized);
                repos
                    .entry(key)
                    .or_insert_with(|| CandidateSet::new(len))
                    .insert(index, len);
            }
            let account_start = account_data.len() as u32;
            for account in &node.accounts {
                normalize_into(&account.slug, &mut normalized);
                let slug = interner.intern(&normalized);
                normalize_into(&account.provider, &mut normalized);
                let provider = interner.intern(&normalized);
                let usable = usage_usable(account.usage.as_ref());
                if usable {
                    accounts
                        .entry(slug)
                        .or_insert_with(|| CandidateSet::new(len))
                        .insert(index, len);
                    providers
                        .entry(provider)
                        .or_insert_with(|| CandidateSet::new(len))
                        .insert(index, len);
                    account_provider_pairs.insert(account_provider_key(slug, provider));
                }
                account_data.push(CompactAccount::new(
                    slug,
                    provider,
                    usage_headroom(account.usage.as_ref()),
                    usable,
                ));
            }
            let account_len = (account_data.len() as u32 - account_start) as u16;
            nodes.push(CompactNode {
                id: node.id,
                name_start,
                name_len,
                online: node.online,
                os: os_key as u16,
                arch: arch_key as u16,
                account_start,
                account_len,
                max_concurrency: node.max_concurrency as u16,
                active_turns: node.active_turns as u16,
                cpu_load: compact_load(node.cpu_load),
                memory_load: compact_load(node.memory_load),
            });
        }

        let tie_order = static_order(&nodes, &name_blob);
        let mut static_rank = vec![0_u32; nodes.len()];
        for (rank, index) in tie_order.iter().enumerate() {
            static_rank[*index as usize] = rank as u32;
        }
        let base_order = Arc::new(ordered_candidates(
            &nodes,
            &account_data,
            (0..nodes.len() as u32).collect(),
            None,
            None,
            &static_rank,
        ));

        Ok(Self {
            nodes,
            names: name_blob,
            interner,
            account_data,
            all,
            tags,
            repos,
            os,
            arch,
            accounts,
            providers,
            base_order,
            static_rank,
            account_orders: RwLock::new(HashMap::new()),
            provider_orders: RwLock::new(HashMap::new()),
            account_provider_orders: RwLock::new(HashMap::new()),
        })
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Approximate bytes inspected by one indexed placement for `request`.
    /// The model counts the selected bitset index, random-access bit words, and
    /// compact candidate records rather than every advertised node.
    pub fn scan_memory_estimate(&self, request: &PlacementRequest) -> usize {
        let mut normalized;
        let request = if request.is_normalized() {
            request
        } else {
            normalized = request.clone();
            normalized.dedupe();
            &normalized
        };
        let Some(sets) = self.indexed_sets(request) else {
            return 0;
        };
        let scan = sets
            .iter()
            .min_by_key(|set| set.len())
            .copied()
            .unwrap_or(&self.all);
        let candidates = scan.len();
        if candidates * candidates > self.nodes.len() {
            let inspected = self
                .priority_order(request)
                .map(|order| {
                    order
                        .iter()
                        .position(|index| {
                            let index = *index as usize;
                            sets.iter().all(|set| set.contains(index))
                                && self.passes_dynamic_hard(index, request)
                        })
                        .map(|position| position + 1)
                        .unwrap_or(order.len())
                })
                .unwrap_or(0);
            return scan.memory()
                + inspected * (std::mem::size_of::<CompactNode>() + 4 + sets.len() * 8);
        }
        scan.memory()
            + candidates * std::mem::size_of::<CompactNode>()
            + candidates * sets.len() * 8
    }

    /// Approximate retained bytes in the compact index. This is intended for
    /// capacity planning and benchmarks rather than exact allocator accounting.
    pub fn memory_estimate(&self) -> usize {
        fn map_estimate<K, V>(map: &HashMap<K, V>) -> usize {
            map.len() * (std::mem::size_of::<K>() + std::mem::size_of::<V>() + 8)
        }
        let nodes = self.nodes.len() * std::mem::size_of::<CompactNode>() + self.names.len();
        let account_data = self.account_data.len() * std::mem::size_of::<CompactAccount>();
        let bitsets = [
            &self.tags,
            &self.repos,
            &self.os,
            &self.arch,
            &self.accounts,
            &self.providers,
        ]
        .into_iter()
        .map(|map| map_estimate(map) + map.values().map(CandidateSet::memory).sum::<usize>())
        .sum::<usize>();
        let cached_orders = |orders: &RwLock<HashMap<u64, Arc<Vec<u32>>>>| {
            orders
                .read()
                .map(|orders| orders.values().map(|order| order.len() * 4).sum::<usize>())
                .unwrap_or(0)
        };
        let orders = self.base_order.len() * 4
            + self.static_rank.len() * 4
            + self
                .account_orders
                .read()
                .map(|orders| orders.values().map(|order| order.len() * 4).sum::<usize>())
                .unwrap_or(0)
            + self
                .provider_orders
                .read()
                .map(|orders| orders.values().map(|order| order.len() * 4).sum::<usize>())
                .unwrap_or(0)
            + cached_orders(&self.account_provider_orders);
        std::mem::size_of::<Self>()
            + nodes
            + account_data
            + self.interner.memory_estimate()
            + bitsets
            + orders
            + self.all.memory()
    }

    fn node_name(&self, index: usize) -> &str {
        compact_name(&self.names, &self.nodes[index])
    }

    fn indexed_sets<'a>(&'a self, request: &'a PlacementRequest) -> Option<Vec<&'a CandidateSet>> {
        let mut sets = Vec::with_capacity(
            request.tags.len()
                + request.repos.len()
                + usize::from(request.os.is_some())
                + usize::from(request.arch.is_some())
                + usize::from(request.account.is_some())
                + usize::from(request.provider.is_some()),
        );
        for tag in &request.tags {
            let key = self.interner.lookup(tag)?;
            sets.push(self.tags.get(&key)?);
        }
        for repo in &request.repos {
            let key = self.interner.lookup(repo)?;
            sets.push(self.repos.get(&key)?);
        }
        if let Some(os) = &request.os {
            let key = self.interner.lookup(os)?;
            sets.push(self.os.get(&key)?);
        }
        if let Some(arch) = &request.arch {
            let key = self.interner.lookup(arch)?;
            sets.push(self.arch.get(&key)?);
        }
        if let Some(account) = &request.account {
            let key = self.interner.lookup(account)?;
            sets.push(self.accounts.get(&key)?);
        }
        if let Some(provider) = &request.provider {
            let key = self.interner.lookup(provider)?;
            sets.push(self.providers.get(&key)?);
        }
        Some(sets)
    }

    fn request_keys(&self, request: &PlacementRequest) -> (Option<u32>, Option<u32>) {
        (
            request
                .account
                .as_deref()
                .and_then(|account| self.interner.lookup(account)),
            request
                .provider
                .as_deref()
                .and_then(|provider| self.interner.lookup(provider)),
        )
    }

    fn priority_order(&self, request: &PlacementRequest) -> Option<Arc<Vec<u32>>> {
        let account = match &request.account {
            Some(account) => Some(self.interner.lookup(account)?),
            None => None,
        };
        let provider = match &request.provider {
            Some(provider) => Some(self.interner.lookup(provider)?),
            None => None,
        };
        if let (Some(account), Some(provider)) = (account, provider) {
            let account_set = self.accounts.get(&account)?;
            let provider_set = self.providers.get(&provider)?;
            let (scan, other) = if account_set.len() <= provider_set.len() {
                (account_set, provider_set)
            } else {
                (provider_set, account_set)
            };
            return cached_order(
                &self.account_provider_orders,
                account_provider_key(account, provider),
                || {
                    let candidates = scan
                        .ones()
                        .filter(|index| {
                            other.contains(*index)
                                && has_account(
                                    &self.account_data,
                                    &self.nodes[*index],
                                    Some(account),
                                    Some(provider),
                                )
                        })
                        .map(|index| index as u32)
                        .collect();
                    ordered_candidates(
                        &self.nodes,
                        &self.account_data,
                        candidates,
                        Some(account),
                        Some(provider),
                        &self.static_rank,
                    )
                },
            );
        }
        if let Some(account) = account {
            let set = self.accounts.get(&account)?;
            return cached_order(&self.account_orders, account, || {
                ordered_candidates(
                    &self.nodes,
                    &self.account_data,
                    set.ones().map(|index| index as u32).collect(),
                    Some(account),
                    None,
                    &self.static_rank,
                )
            });
        }
        if let Some(provider) = provider {
            let set = self.providers.get(&provider)?;
            return cached_order(&self.provider_orders, provider, || {
                ordered_candidates(
                    &self.nodes,
                    &self.account_data,
                    set.ones().map(|index| index as u32).collect(),
                    None,
                    Some(provider),
                    &self.static_rank,
                )
            });
        }
        Some(Arc::clone(&self.base_order))
    }

    fn passes_dynamic_hard(&self, index: usize, request: &PlacementRequest) -> bool {
        let node = &self.nodes[index];
        if request.require_online && !node.online {
            return false;
        }
        if node.active_turns >= node.max_concurrency {
            return false;
        }
        let (account, provider) = self.request_keys(request);
        if account.is_some()
            && provider.is_some()
            && !has_account(&self.account_data, node, account, provider)
        {
            return false;
        }
        if let Some(required) = request.min_quota_headroom_pct {
            let (account, provider) = self.request_keys(request);
            return best_quota(&self.account_data, node, account, provider)
                .is_some_and(|headroom| headroom >= required);
        }
        true
    }

    fn hard_rejections(&self, index: usize, request: &PlacementRequest) -> Vec<String> {
        let node = &self.nodes[index];
        let mut reasons = Vec::new();
        if request.require_online && !node.online {
            reasons.push("offline".into());
        }
        if node.active_turns >= node.max_concurrency {
            reasons.push(format!(
                "concurrency saturated ({}/{})",
                node.active_turns, node.max_concurrency
            ));
        }
        for tag in &request.tags {
            let present = self
                .interner
                .lookup(tag)
                .and_then(|key| self.tags.get(&key))
                .is_some_and(|set| set.contains(index));
            if !present {
                reasons.push(format!("missing tag:{tag}"));
            }
        }
        for repo in &request.repos {
            let present = self
                .interner
                .lookup(repo)
                .and_then(|key| self.repos.get(&key))
                .is_some_and(|set| set.contains(index));
            if !present {
                reasons.push(format!("missing repo:{repo}"));
            }
        }
        if let Some(os) = &request.os
            && self.interner.lookup(os) != Some(u32::from(node.os))
        {
            reasons.push(format!(
                "wrong os ({} != {os})",
                self.interner.value(u32::from(node.os))
            ));
        }
        if let Some(arch) = &request.arch
            && self.interner.lookup(arch) != Some(u32::from(node.arch))
        {
            reasons.push(format!(
                "wrong arch ({} != {arch})",
                self.interner.value(u32::from(node.arch))
            ));
        }
        let (account_key, provider_key) = self.request_keys(request);
        if request.account.is_some() && !has_account(&self.account_data, node, account_key, None) {
            reasons.push(format!(
                "missing account:{}",
                request.account.as_deref().unwrap_or_default()
            ));
        }
        if request.provider.is_some() && !has_account(&self.account_data, node, None, provider_key)
        {
            reasons.push(format!(
                "missing provider:{}",
                request.provider.as_deref().unwrap_or_default()
            ));
        }
        if let Some(required) = request.min_quota_headroom_pct {
            match best_quota(&self.account_data, node, account_key, provider_key) {
                Some(headroom) if headroom >= required => {}
                Some(headroom) => reasons.push(format!(
                    "quota headroom too low ({headroom:.1}% < {required:.1}%)"
                )),
                None => reasons.push("quota headroom unknown".into()),
            }
        }
        reasons
    }

    fn candidate_score(&self, index: usize, request: &PlacementRequest) -> PlacementScore {
        let node = &self.nodes[index];
        let (account, provider) = self.request_keys(request);
        PlacementScore {
            quota_headroom_pct: best_quota(&self.account_data, node, account, provider),
            concurrency_ratio: node.concurrency_ratio(),
            cpu_load: expanded_load(node.cpu_load),
            memory_load: expanded_load(node.memory_load),
        }
    }

    fn better(
        &self,
        best: Option<(usize, PlacementScore)>,
        index: usize,
        score: PlacementScore,
    ) -> Option<(usize, PlacementScore)> {
        let Some((best_index, best_score)) = best else {
            return Some((index, score));
        };
        let quota = score.quota_headroom_pct.unwrap_or(-1.0);
        let best_quota = best_score.quota_headroom_pct.unwrap_or(-1.0);
        let ordering = quota
            .total_cmp(&best_quota)
            .then_with(|| {
                score
                    .concurrency_ratio
                    .total_cmp(&best_score.concurrency_ratio)
                    .reverse()
            })
            .then_with(|| score.cpu_load.total_cmp(&best_score.cpu_load).reverse())
            .then_with(|| {
                score
                    .memory_load
                    .total_cmp(&best_score.memory_load)
                    .reverse()
            })
            .then_with(|| {
                self.node_name(index)
                    .cmp(self.node_name(best_index))
                    .reverse()
            });
        if ordering == std::cmp::Ordering::Greater {
            Some((index, score))
        } else {
            Some((best_index, best_score))
        }
    }

    /// Selects the best node without allocating an explanation. This is the hot
    /// placement path used by launch automation.
    pub fn select(&self, request: &PlacementRequest) -> Option<usize> {
        let mut normalized;
        let request = if request.is_normalized() {
            request
        } else {
            normalized = request.clone();
            normalized.dedupe();
            &normalized
        };
        let sets = self.indexed_sets(request)?;
        let scan = sets
            .iter()
            .min_by_key(|set| set.len())
            .copied()
            .unwrap_or(&self.all);
        if scan.len() * scan.len() > self.nodes.len() {
            let order = self.priority_order(request)?;
            for index in order.iter() {
                let index = usize::try_from(*index).ok()?;
                if !sets.iter().all(|set| set.contains(index)) {
                    continue;
                }
                if self.passes_dynamic_hard(index, request) {
                    return Some(index);
                }
            }
            return None;
        }
        let mut best = None;
        for index in scan.ones() {
            if index >= self.nodes.len()
                || !sets
                    .iter()
                    .all(|set| std::ptr::eq(*set, scan) || set.contains(index))
            {
                continue;
            }
            if !self.passes_dynamic_hard(index, request) {
                continue;
            }
            let score = self.candidate_score(index, request);
            best = self.better(best, index, score);
        }
        best.map(|(index, _)| index)
    }

    /// Selects the best node and returns its placement metadata without
    /// explaining every rejected alternative. Launch automation should use this
    /// fast path; `place` remains available for operator-facing diagnostics.
    pub fn decide(&self, request: &PlacementRequest) -> Option<PlacementDecision> {
        let mut normalized = request.clone();
        normalized.dedupe();
        let index = self.select(&normalized)?;
        let node = &self.nodes[index];
        Some(PlacementDecision {
            node: node.id,
            node_name: self.node_name(index).to_owned(),
            score: self.candidate_score(index, &normalized),
            matched_constraints: normalized.constraint_labels(),
        })
    }

    /// Places a workload and returns an operator-facing explanation for both the
    /// selected node and rejected alternatives.
    pub fn place(&self, request: &PlacementRequest) -> PlacementOutcome {
        let mut normalized = request.clone();
        normalized.dedupe();
        let selected = self.select(&normalized);
        let mut rejections = Vec::new();
        for index in 0..self.nodes.len() {
            if Some(index) == selected {
                continue;
            }
            let reasons = self.hard_rejections(index, &normalized);
            if reasons.is_empty() {
                let score = self.candidate_score(index, &normalized);
                rejections.push(NodeRejection {
                    node_name: self.node_name(index).to_owned(),
                    reasons: vec![format!(
                        "lower placement score (quota={}, concurrency={:.2}, cpu={:.0}%, memory={:.0}%)",
                        score
                            .quota_headroom_pct
                            .map(|value| format!("{value:.0}%"))
                            .unwrap_or_else(|| "unknown".into()),
                        score.concurrency_ratio,
                        score.cpu_load * 100.0,
                        score.memory_load * 100.0
                    )],
                });
            } else {
                rejections.push(NodeRejection {
                    node_name: self.node_name(index).to_owned(),
                    reasons,
                });
            }
        }
        let decision = selected.map(|index| {
            let node = &self.nodes[index];
            PlacementDecision {
                node: node.id,
                node_name: self.node_name(index).to_owned(),
                score: self.candidate_score(index, &normalized),
                matched_constraints: normalized.constraint_labels(),
            }
        });
        PlacementOutcome {
            decision,
            nodes_total: self.nodes.len(),
            nodes_rejected: rejections.len(),
            rejections,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UsageWindow;

    fn account(slug: &str, provider: &str, used_pct: f32) -> NodeAccountCapability {
        NodeAccountCapability {
            slug: slug.into(),
            provider: provider.into(),
            usage: Some(UsageState::Fresh(vec![UsageWindow {
                label: "5h".into(),
                used_pct,
                resets_at: None,
            }])),
        }
    }

    fn node(name: &str) -> NodeAdvertisement {
        NodeAdvertisement {
            os: "linux".into(),
            arch: "x86_64".into(),
            max_concurrency: 4,
            ..NodeAdvertisement::local(name)
        }
    }

    #[test]
    fn parses_operator_requirements() {
        let mut request = PlacementRequest::default();
        request.parse_requirement("tag:linux").unwrap();
        request.parse_requirement("repo:hyperlattice").unwrap();
        request.parse_requirement("gpu").unwrap();
        request.parse_requirement("quota:25%").unwrap();
        assert_eq!(request.tags, vec!["gpu", "linux"]);
        assert_eq!(request.repos, vec!["hyperlattice"]);
        assert_eq!(request.min_quota_headroom_pct, Some(25.0));
    }

    #[test]
    fn selects_the_highest_quota_least_loaded_matching_node() {
        let mut first = node("first");
        first.tags.insert("linux".into());
        first.repos.insert("hyperlattice".into());
        first.accounts.push(account("codex-main", "codex", 40.0));
        first.active_turns = 2;
        let mut second = node("second");
        second.tags.insert("linux".into());
        second.repos.insert("hyperlattice".into());
        second.accounts.push(account("codex-main", "codex", 20.0));
        second.active_turns = 1;
        let index = NodeIndex::build(&[first, second]).unwrap();
        let mut request = PlacementRequest::default();
        request.parse_requirement("tag:linux").unwrap();
        request.parse_requirement("repo:hyperlattice").unwrap();
        request.parse_requirement("provider:codex").unwrap();
        let outcome = index.place(&request);
        assert_eq!(outcome.decision.unwrap().node_name, "second");
    }

    #[test]
    fn provider_scans_do_not_use_quota_from_other_providers() {
        let mut misleading = node("misleading-provider");
        misleading.tags.insert("batch".into());
        misleading
            .accounts
            .push(account("claude-main", "claude", 0.0));
        misleading
            .accounts
            .push(account("codex-main", "codex", 90.0));
        let mut right = node("right-provider");
        right.tags.insert("batch".into());
        right.accounts.push(account("codex-main", "codex", 20.0));
        let fillers: Vec<_> = (0..100)
            .map(|index| {
                let mut filler = node(&format!("provider-filler-{index:03}"));
                filler.tags.insert("batch".into());
                filler
            })
            .collect();
        let mut nodes = vec![misleading, right];
        nodes.extend(fillers);
        let index = NodeIndex::build(&nodes).unwrap();
        let mut request = PlacementRequest::default();
        request.parse_requirement("tag:batch").unwrap();
        request.parse_requirement("provider:codex").unwrap();
        assert_eq!(index.select(&request), Some(1));
    }

    #[test]
    fn exact_account_provider_pairs_do_not_use_unfiltered_account_quota() {
        let mut misleading = node("misleading");
        misleading.accounts.push(account("main", "claude", 0.0));
        misleading.accounts.push(account("main", "codex", 90.0));
        let mut right = node("right");
        right.accounts.push(account("main", "codex", 20.0));
        right.tags.insert("batch".into());
        misleading.tags.insert("batch".into());
        let fillers: Vec<_> = (0..100)
            .map(|index| {
                let mut filler = node(&format!("filler-{index:03}"));
                filler.tags.insert("batch".into());
                filler
            })
            .collect();
        let mut nodes = vec![misleading, right];
        nodes.extend(fillers);
        let index = NodeIndex::build(&nodes).unwrap();
        let mut request = PlacementRequest::default();
        request.parse_requirement("tag:batch").unwrap();
        request.parse_requirement("account:main").unwrap();
        request.parse_requirement("provider:codex").unwrap();
        assert_eq!(index.select(&request), Some(1));
    }

    #[test]
    fn exact_account_provider_pairs_must_come_from_the_same_account() {
        let mut mixed = node("mixed");
        mixed.accounts.push(account("main", "claude", 0.0));
        mixed.accounts.push(account("other", "codex", 0.0));
        let nodes = vec![mixed];
        let index = NodeIndex::build(&nodes).unwrap();
        let mut request = PlacementRequest::default();
        request.parse_requirement("account:main").unwrap();
        request.parse_requirement("provider:codex").unwrap();
        assert_eq!(index.select(&request), None);
    }

    #[test]
    fn dense_candidate_sets_iterate_each_matching_node_once() {
        let nodes: Vec<_> = (0..10)
            .map(|index| {
                let mut node = node(&format!("dense-{index}"));
                node.tags.insert("linux".into());
                node.active_turns = index % 4;
                node
            })
            .collect();
        let index = NodeIndex::build(&nodes).unwrap();
        let mut request = PlacementRequest::default();
        request.parse_requirement("tag:linux").unwrap();
        let linux = index.interner.lookup("linux").unwrap();
        assert_eq!(index.tags[&linux].len(), 10);
        assert!(index.select(&request).is_some());
        let outcome = index.place(&request);
        assert_eq!(outcome.decision.unwrap().node_name, "dense-0");
    }

    #[test]
    fn rejects_hard_constraints_with_reasons() {
        let mut offline = node("offline");
        offline.online = false;
        let mut saturated = node("saturated");
        saturated.active_turns = 4;
        let mut wrong_os = node("wrong-os");
        wrong_os.os = "macos".into();
        let index = NodeIndex::build(&[offline, saturated, wrong_os]).unwrap();
        let mut request = PlacementRequest::default();
        request.parse_requirement("os:linux").unwrap();
        let outcome = index.place(&request);
        assert!(outcome.decision.is_none());
        assert_eq!(outcome.nodes_rejected, 3);
        assert!(
            outcome
                .rejections
                .iter()
                .any(|rejection| rejection.reasons.iter().any(|reason| reason == "offline"))
        );
        assert!(outcome.rejections.iter().any(|rejection| {
            rejection
                .reasons
                .iter()
                .any(|reason| reason.contains("concurrency saturated"))
        }));
        assert!(outcome.rejections.iter().any(|rejection| {
            rejection
                .reasons
                .iter()
                .any(|reason| reason.contains("wrong os"))
        }));
    }

    #[test]
    fn quota_headroom_uses_the_most_constraining_window() {
        let usage = UsageState::Fresh(vec![
            UsageWindow {
                label: "5h".into(),
                used_pct: 20.0,
                resets_at: None,
            },
            UsageWindow {
                label: "7d".into(),
                used_pct: 70.0,
                resets_at: None,
            },
        ]);
        assert_eq!(usage_headroom(Some(&usage)), Some(30.0));
    }

    #[test]
    fn signed_out_accounts_do_not_match_provider_constraints() {
        let mut node = node("node");
        node.accounts.push(NodeAccountCapability {
            slug: "codex-main".into(),
            provider: "codex".into(),
            usage: Some(UsageState::SignedOut),
        });
        let index = NodeIndex::build(&[node]).unwrap();
        let mut request = PlacementRequest::default();
        request.parse_requirement("provider:codex").unwrap();
        assert!(index.select(&request).is_none());
    }

    #[test]
    fn duplicate_names_are_rejected_case_insensitively() {
        assert!(NodeIndex::build(&[node("one"), node("ONE")]).is_err());
    }
}
