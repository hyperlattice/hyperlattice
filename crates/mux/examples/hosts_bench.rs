use hl_mux::hosts::{add_host, resolve_host};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Instant;

#[derive(Serialize, Deserialize)]
struct LegacyHost {
    endpoint: String,
    token: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct LegacyHostsFile {
    #[serde(default)]
    hosts: BTreeMap<String, LegacyHost>,
}

fn time_mut(iterations: usize, mut operation: impl FnMut()) -> std::time::Duration {
    let start = Instant::now();
    for _ in 0..iterations {
        operation();
    }
    start.elapsed()
}

fn main() {
    let temp = tempfile::tempdir().unwrap();
    let hosts = 4096;
    let target = format!("host-{}", hosts - 1);
    let mut legacy = BTreeMap::new();
    for index in 0..hosts {
        let name = format!("host-{index}");
        let endpoint = format!("ssh://builder{index}@example.com/127.0.0.1:7411");
        legacy.insert(
            name.clone(),
            LegacyHost {
                endpoint: endpoint.clone(),
                token: Some(format!("token-{index}")),
            },
        );
        add_host(
            temp.path(),
            &name,
            &endpoint,
            Some(format!("token-{index}")),
            false,
        )
        .unwrap();
    }
    let legacy_bytes = toml::to_string(&LegacyHostsFile { hosts: legacy })
        .unwrap()
        .into_bytes();
    let legacy_path = temp.path().join("legacy-hosts.toml");
    std::fs::write(&legacy_path, &legacy_bytes).unwrap();
    let optimized_bytes =
        std::fs::read(temp.path().join("hosts").join(format!("{target}.toml"))).unwrap();

    let iterations = 200;
    let baseline = time_mut(iterations, || {
        let bytes = std::fs::read(&legacy_path).unwrap();
        let mut file = toml::from_slice::<LegacyHostsFile>(&bytes).unwrap();
        std::hint::black_box(file.hosts.remove(&target).unwrap());
    });
    let optimized = time_mut(iterations, || {
        std::hint::black_box(resolve_host(temp.path(), &target).unwrap());
    });

    let speedup = baseline.as_secs_f64() / optimized.as_secs_f64();
    let memory_reduction = legacy_bytes.len() as f64 / optimized_bytes.len() as f64;
    println!("hosts={hosts} iterations={iterations}");
    println!(
        "resolve baseline={:?} optimized={:?} speedup={:.1}x",
        baseline / iterations as u32,
        optimized / iterations as u32,
        speedup
    );
    println!(
        "resolve working-memory baseline={}B optimized={}B reduction={:.1}x",
        legacy_bytes.len(),
        optimized_bytes.len(),
        memory_reduction
    );
}
