//! The key and monthly budget stay local. Only the explicit query goes to Exa.
use super::*;
use hl_core::{Post, PostId};
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Cache {
    month: String,
    spent: u32,
    entries: BTreeMap<String, Entry>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    at: chrono::DateTime<Utc>,
    results: String,
    thread: Option<SessionId>,
}
pub(super) fn set_key(shared: &Shared, key: &str) -> Result<(), String> {
    if key.trim().len() > 512 || key.trim().contains(char::is_control) {
        return Err("Invalid search key".into());
    }
    write_private(&shared.home.folder().join("exa.key"), key.trim().as_bytes()).map_err(err)
}

pub(super) async fn run(
    shared: &Shared,
    id: LoopId,
    thread: Option<SessionId>,
    query: &str,
) -> Result<String, String> {
    let _guard = shared.loops.search.lock().await;
    let query = query.trim();
    if query.is_empty() || query.len() > 400 || crate::share::prose(query) != query {
        return Err("Use a short, public search query without secrets or local paths".into());
    }
    let settings = shared.settings();
    if settings.paused {
        return Err("Sharing is paused".into());
    }
    let now = Utc::now();
    let month = now.format("%Y-%m").to_string();
    let mut cache = shared
        .loops
        .get()
        .local
        .searches
        .get(&id)
        .cloned()
        .unwrap_or_default();
    if cache.month != month {
        cache = Cache {
            month,
            ..Default::default()
        }
    }
    if let Some(entry) = cache.entries.get(query)
        && now - entry.at < chrono::Duration::hours(24)
    {
        return Ok(entry.results.clone());
    }
    let key = std::fs::read_to_string(shared.home.folder().join("exa.key")).unwrap_or_default();
    if key.is_empty() {
        return Err("Set the Exa key in Settings first".into());
    }
    if cache.spent >= settings.search_budget {
        return Err("This loop has used its monthly search budget".into());
    }
    cache.spent += 1;
    cache
        .entries
        .retain(|_, v| now - v.at < chrono::Duration::hours(24));
    shared.loops.get().save(shared, |local| {
        local.searches.insert(id, cache.clone());
    })?;
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "Could not initialize HTTPS")?;
    let response=client.post("https://api.exa.ai/search").header("x-api-key",key)
        .json(&serde_json::json!({"query":query,"numResults":5,"contents":{"highlights":{"numSentences":2}}}))
        .send().await.map_err(|_|"Cannot reach Exa")?.error_for_status().map_err(|_|"Exa declined the search. Check the API key and credits")?;
    let body: Value = response.json().await.map_err(|_| "Invalid Exa response")?;
    let mut page = hl_loop::Page::default();
    page.push(serde_json::json!({"source":"Exa","requested_by":thread,"query":query}));
    for item in body["results"]
        .as_array()
        .ok_or("No Exa results")?
        .iter()
        .take(5)
    {
        let short = |v: &Value| {
            v.as_str()
                .unwrap_or_default()
                .chars()
                .take(400)
                .collect::<String>()
        };
        page.push(serde_json::json!({"title":short(&item["title"]),"url":short(&item["url"]),"excerpt":short(&item["highlights"][0])}));
    }
    let results = page.finish();
    cache.entries.insert(
        query.to_owned(),
        Entry {
            at: now,
            results: results.clone(),
            thread,
        },
    );
    shared.loops.get().save(shared, |local| {
        local.searches.insert(id, cache);
    })?;
    Ok(results)
}

// Use public package names only. Arbitrary manifest keys may identify private projects.
fn packages(root: &Path) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let read = |name: &str| {
        let path = root.join(name);
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 1_000_000 {
            return None;
        }
        std::fs::read_to_string(path).ok()
    };
    if let Some(js) = read("package.json").and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
        for name in [
            "react",
            "vue",
            "next",
            "typescript",
            "vite",
            "express",
            "svelte",
            "webpack",
            "electron",
        ] {
            if !js["dependencies"][name].is_null() || !js["devDependencies"][name].is_null() {
                names.insert(name.to_owned());
            }
        }
    }
    if let Some(toml) = read("Cargo.toml").and_then(|s| s.parse::<toml::Table>().ok()) {
        for name in [
            "serde", "tokio", "reqwest", "axum", "clap", "tauri", "rusqlite", "rustls",
        ] {
            if toml.get("dependencies").and_then(|d| d.get(name)).is_some() {
                names.insert(name.to_owned());
            }
        }
    }
    names
}

pub(super) fn monitor(shared: &Arc<Shared>) {
    let weak = Arc::downgrade(shared);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(600)).await;
            let Some(shared) = weak.upgrade() else { return };
            let settings = shared.settings();
            if !settings.changelogs || settings.paused {
                continue;
            }
            let Ok(trees) = shared.reader().and_then(|s| s.worktrees().map_err(err)) else {
                continue;
            };
            let loops = {
                let d = shared.loops.get();
                d.state
                    .loops
                    .values()
                    .filter(|s| {
                        d.joined(s, shared.machine)
                            && s.role(shared.machine) >= Some(Role::Participant)
                    })
                    .map(|s| (s.info.id, s.info.repo))
                    .collect::<Vec<_>>()
            };
            for (id, repo) in loops {
                let Some(root) = trees
                    .iter()
                    .find(|t| t.repo.id == repo)
                    .and_then(|t| t.path.as_ref())
                else {
                    continue;
                };
                for name in packages(root) {
                    if !shared.settings().changelogs || shared.settings().paused {
                        break;
                    }
                    let query = format!(
                        "{name} official release notes changelog {}",
                        Utc::now().format("%G-W%V")
                    );
                    let req = RequestId::new(format!("monitor:{}:{id}:{query}", shared.machine));
                    if shared
                        .loops
                        .get()
                        .requests
                        .contains(&(shared.machine, req.clone()))
                    {
                        continue;
                    }
                    let Ok(results) = run(&shared, id, None, &query).await else {
                        break;
                    };
                    let post = Post {
                        id: PostId::random(),
                        machine: shared.machine,
                        thread: None,
                        text: results.chars().take(1800).collect(),
                        to: Vec::new(),
                        at: Utc::now(),
                    };
                    let _ = apply(&shared, vec![(id, req, LoopAction::Post(post))]).await;
                }
            }
        }
    });
}
