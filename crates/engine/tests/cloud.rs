use hl_engine::cloud::{
    CloudFleetDriver, CloudSessionDirectory, CloudWorkerCache, CloudWorkerCacheSet,
    CreateSessionRequest, DevinCloudApi, DevinCloudBackend, DevinSessionStatus,
    DevinSessionStatusDetail, MessageTail, SessionsQuery, SessionsSyncState, WorkerPollOutcome,
    WorkerStatusSnapshot,
};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Debug)]
struct Route {
    method: &'static str,
    path: String,
    status: u16,
    body: String,
}

#[derive(Clone, Debug)]
struct Request {
    method: String,
    path: String,
    body: String,
    authorization: Option<String>,
}

async fn start_server(
    routes: Vec<Route>,
) -> (
    String,
    Arc<Mutex<Vec<Request>>>,
    tokio::task::JoinHandle<Vec<String>>,
) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let worker_requests = Arc::clone(&requests);
    let handle = tokio::spawn(async move {
        let mut failures = Vec::new();
        for route in routes {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            if request.method != route.method {
                failures.push(format!(
                    "expected {} but got {} for {}",
                    route.method, request.method, request.path
                ));
            }
            if route.path != "*" && request.path != route.path {
                failures.push(format!(
                    "expected path {} but got {}",
                    route.path, request.path
                ));
            }
            worker_requests.lock().unwrap().push(request);
            write_response(&mut stream, route.status, &route.body).await;
        }
        failures
    });
    (format!("http://127.0.0.1:{port}"), requests, handle)
}

async fn start_delayed_session_server(
    delay: std::time::Duration,
    requests: usize,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let mut tasks = Vec::new();
        for _ in 0..requests {
            let (mut stream, _) = listener.accept().await.unwrap();
            tasks.push(tokio::spawn(async move {
                let _request = read_request(&mut stream).await;
                tokio::time::sleep(delay).await;
                write_response(&mut stream, 200, &session_json(10)).await;
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

async fn read_request(stream: &mut TcpStream) -> Request {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk).await.unwrap();
        assert_ne!(read, 0, "client closed before sending headers");
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(end) = find_subslice(&bytes, b"\r\n\r\n") {
            break end + 4;
        }
    };
    let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
    if headers
        .lines()
        .any(|line| line.eq_ignore_ascii_case("expect: 100-continue"))
    {
        stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .await
            .unwrap();
    }
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while bytes.len() < header_end + content_length {
        let read = stream.read(&mut chunk).await.unwrap();
        assert_ne!(read, 0, "client closed before sending body");
        bytes.extend_from_slice(&chunk[..read]);
    }
    let head: Vec<_> = headers.lines().collect();
    let mut request_parts = head[0].split_whitespace();
    let method = request_parts.next().unwrap().to_owned();
    let path = request_parts.next().unwrap().to_owned();
    let authorization = headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("authorization")
            .then(|| value.trim().to_owned())
    });
    Request {
        method,
        path,
        body: String::from_utf8_lossy(&bytes[header_end..header_end + content_length]).into_owned(),
        authorization,
    }
}

fn find_subslice(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    bytes
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn write_response(stream: &mut TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        _ => "Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
}

fn session_json(updated_at: i64) -> String {
    format!(
        r#"{{"session_id":"devin-one","url":"https://app.devin.ai/sessions/devin-one","status":"running","status_detail":"working","tags":[],"org_id":"org-test","created_at":1,"updated_at":{updated_at},"acus_consumed":0.1,"pull_requests":[],"is_archived":false}}"#
    )
}

fn listed_session_json(id: &str, updated_at: i64) -> String {
    format!(
        r#"{{"session_id":"{id}","url":"https://app.devin.ai/sessions/{id}","status":"running","status_detail":"working","tags":[],"org_id":"org-test","created_at":1,"updated_at":{updated_at},"acus_consumed":0.1,"pull_requests":[],"is_archived":false}}"#
    )
}

fn message(id: &str, created_at: i64) -> String {
    format!(
        r#"{{"event_id":"{id}","source":"devin","message":"message {id}","created_at":{created_at}}}"#
    )
}

fn api() -> DevinCloudApi {
    DevinCloudApi::new("org-test", "test-token").unwrap()
}

#[tokio::test]
async fn api_client_constructs_and_executes_session_requests() {
    let session = session_json(10);
    let (base, requests, server) = start_server(vec![
        Route {
            method: "POST",
            path: "/v3/organizations/org-test/sessions".into(),
            status: 200,
            body: session.clone(),
        },
        Route {
            method: "GET",
            path: "/v3/organizations/org-test/sessions/devin-one".into(),
            status: 200,
            body: session.clone(),
        },
        Route {
            method: "POST",
            path: "/v3/organizations/org-test/sessions/devin-one/messages".into(),
            status: 200,
            body: session.clone(),
        },
        Route {
            method: "DELETE",
            path: "/v3/organizations/org-test/sessions/devin-one".into(),
            status: 200,
            body: session,
        },
    ])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();

    let created = client
        .create_session(&CreateSessionRequest::new("fix the tests"))
        .await
        .unwrap();
    assert_eq!(created.session_id, "devin-one");
    assert_eq!(
        client.get_session("devin-one").await.unwrap().updated_at,
        10
    );
    client.send_message("devin-one", "continue").await.unwrap();
    client.terminate_session("devin-one").await.unwrap();

    let failures = server.await.unwrap();
    assert!(failures.is_empty(), "{failures:?}");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(
        requests
            .iter()
            .all(|request| request.authorization.as_deref() == Some("Bearer test-token"))
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&requests[0].body).unwrap()["prompt"],
        "fix the tests"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&requests[2].body).unwrap()["message"],
        "continue"
    );
}

#[tokio::test]
async fn api_client_executes_archive_and_tag_lifecycle_requests() {
    let archived = session_json(20).replace("\"is_archived\":false", "\"is_archived\":true");
    let (base, requests, server) = start_server(vec![
        Route {
            method: "POST",
            path: "/v3/organizations/org-test/sessions/devin-one/archive".into(),
            status: 200,
            body: archived,
        },
        Route {
            method: "POST",
            path: "/v3/organizations/org-test/sessions/devin-one/unarchive".into(),
            status: 200,
            body: session_json(21),
        },
        Route {
            method: "POST",
            path: "/v3/organizations/org-test/sessions/devin-one/tags".into(),
            status: 200,
            body: r#"{"tags":["orchestrator","run-1"]}"#.to_owned(),
        },
        Route {
            method: "PUT",
            path: "/v3/organizations/org-test/sessions/devin-one/tags".into(),
            status: 200,
            body: r#"{"tags":["run-2"]}"#.to_owned(),
        },
    ])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();

    assert!(
        client
            .archive_session("devin-one")
            .await
            .unwrap()
            .is_archived
    );
    assert!(
        !client
            .unarchive_session("devin-one")
            .await
            .unwrap()
            .is_archived
    );
    assert_eq!(
        client
            .append_session_tags(
                "devin-one",
                &["orchestrator".to_owned(), "run-1".to_owned()]
            )
            .await
            .unwrap(),
        ["orchestrator", "run-1"]
    );
    assert_eq!(
        client
            .replace_session_tags("devin-one", &["run-2".to_owned()])
            .await
            .unwrap(),
        ["run-2"]
    );

    let failures = server.await.unwrap();
    assert!(failures.is_empty(), "{failures:?}");
    let requests = requests.lock().unwrap();
    assert_eq!(requests[2].body, r#"{"tags":["orchestrator","run-1"]}"#);
    assert_eq!(requests[3].body, r#"{"tags":["run-2"]}"#);
}

#[tokio::test]
async fn session_directory_scan_pages_once_then_uses_updated_after_overlap() {
    let page_one = format!(
        r#"{{"items":[{},{}],"has_next_page":true,"end_cursor":"cursor-a"}}"#,
        listed_session_json("devin-one", 100),
        listed_session_json("devin-two", 101)
    );
    let page_two = format!(
        r#"{{"items":[{}],"has_next_page":false,"end_cursor":null}}"#,
        listed_session_json("devin-three", 102)
    );
    let changed_page = format!(
        r#"{{"items":[{},{}],"has_next_page":false,"end_cursor":null}}"#,
        listed_session_json("devin-three", 103),
        listed_session_json("devin-four", 104)
    );
    let sessions_path = "/v3/organizations/org-test/sessions?first=200";
    let cursor_path = "/v3/organizations/org-test/sessions?first=200&after=cursor-a";
    let (base, requests, server) = start_server(vec![
        Route {
            method: "GET",
            path: sessions_path.into(),
            status: 200,
            body: page_one,
        },
        Route {
            method: "GET",
            path: cursor_path.into(),
            status: 200,
            body: page_two,
        },
        Route {
            method: "GET",
            path: "*".into(),
            status: 200,
            body: changed_page,
        },
    ])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();
    let mut state = SessionsSyncState::default();
    let mut ids = Vec::new();

    let first = client
        .scan_changed_sessions(&SessionsQuery::default(), &mut state, |session| {
            ids.push((session.session_id, session.updated_at));
        })
        .await
        .unwrap();
    assert!(first.initial);
    assert_eq!((first.pages, first.sessions), (2, 3));
    assert_eq!(ids.len(), 3);
    let refresh_after = state.refresh_after().unwrap();

    ids.clear();
    let second = client
        .scan_changed_sessions(&SessionsQuery::default(), &mut state, |session| {
            ids.push((session.session_id, session.updated_at));
        })
        .await
        .unwrap();
    assert!(!second.initial);
    assert_eq!((second.pages, second.sessions), (1, 2));
    assert_eq!(
        ids,
        [
            ("devin-three".to_owned(), 103),
            ("devin-four".to_owned(), 104)
        ]
    );

    let failures = server.await.unwrap();
    assert!(failures.is_empty(), "{failures:?}");
    let requests = requests.lock().unwrap();
    let incremental_path = &requests[2].path;
    let (_, query) = incremental_path.split_once('?').unwrap();
    let updated_after = form_urlencoded::parse(query.as_bytes())
        .find_map(|(key, value)| (key == "updated_after").then(|| value.parse::<i64>().unwrap()))
        .unwrap();
    assert_eq!(updated_after, refresh_after - 2);
    assert_eq!(state.highest_updated_at(), Some(104));
    assert_eq!(state.completed_scans(), 2);
}

#[tokio::test]
async fn backend_scan_session_directory_projects_and_evicts_archived_sessions() {
    let running = listed_session_json("devin-one", 100);
    let archived = running.replace("\"is_archived\":false", "\"is_archived\":true");
    let first_page = format!(r#"{{"items":[{running}],"has_next_page":false,"end_cursor":null}}"#);
    let archive_page =
        format!(r#"{{"items":[{archived}],"has_next_page":false,"end_cursor":null}}"#);
    let (base, _requests, server) = start_server(vec![
        Route {
            method: "GET",
            path: "*".into(),
            status: 200,
            body: first_page,
        },
        Route {
            method: "GET",
            path: "*".into(),
            status: 200,
            body: archive_page,
        },
    ])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();
    let backend = DevinCloudBackend::new(Some(client), Default::default());
    let mut state = SessionsSyncState::default();
    let mut directory = CloudSessionDirectory::default();

    backend
        .scan_session_directory(&SessionsQuery::default(), &mut state, &mut directory)
        .await
        .unwrap();
    assert_eq!(directory.len(), 1);
    assert!(directory.get("devin-one").is_some());

    backend
        .scan_session_directory(&SessionsQuery::default(), &mut state, &mut directory)
        .await
        .unwrap();
    assert!(directory.is_empty());
    let failures = server.await.unwrap();
    assert!(failures.is_empty(), "{failures:?}");
}

#[tokio::test]
async fn worker_polling_deduplicates_incremental_pages_and_skips_unchanged_status() {
    let page_one = format!(
        r#"{{"items":[{},{}],"has_next_page":true,"end_cursor":"cursor-a"}}"#,
        message("e1", 1),
        message("e2", 2)
    );
    let page_two = format!(
        r#"{{"items":[{},{}],"has_next_page":false,"end_cursor":null}}"#,
        message("e3", 3),
        message("e4", 4)
    );
    let page_three = format!(
        r#"{{"items":[{},{},{}],"has_next_page":false,"end_cursor":null}}"#,
        message("e3", 3),
        message("e4", 4),
        message("e5", 5)
    );
    let message_path = "/v3/organizations/org-test/sessions/devin-one/messages?first=200";
    let cursor_path =
        "/v3/organizations/org-test/sessions/devin-one/messages?first=200&after=cursor-a";
    let session_path = "/v3/organizations/org-test/sessions/devin-one";
    let (base, requests, server) = start_server(vec![
        Route {
            method: "GET",
            path: session_path.into(),
            status: 200,
            body: session_json(10),
        },
        Route {
            method: "GET",
            path: message_path.into(),
            status: 200,
            body: page_one,
        },
        Route {
            method: "GET",
            path: cursor_path.into(),
            status: 200,
            body: page_two,
        },
        Route {
            method: "GET",
            path: session_path.into(),
            status: 200,
            body: session_json(10),
        },
        Route {
            method: "GET",
            path: session_path.into(),
            status: 200,
            body: session_json(11),
        },
        Route {
            method: "GET",
            path: cursor_path.into(),
            status: 200,
            body: page_three,
        },
    ])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();
    let mut cache = CloudWorkerCache::new(MessageTail::new(3, 8192));

    let first = client
        .poll_worker_tail("devin-one", &mut cache)
        .await
        .unwrap();
    assert!(matches!(first, WorkerPollOutcome::Updated { pages: 2, .. }));
    let second = client
        .poll_worker_tail("devin-one", &mut cache)
        .await
        .unwrap();
    assert!(matches!(second, WorkerPollOutcome::Unchanged { .. }));
    let third = client
        .poll_worker_tail("devin-one", &mut cache)
        .await
        .unwrap();
    assert!(matches!(third, WorkerPollOutcome::Updated { pages: 1, .. }));

    let ids: Vec<_> = cache
        .tail()
        .messages()
        .map(|message| message.event_id.as_str())
        .collect();
    assert_eq!(ids, ["e3", "e4", "e5"]);
    assert_eq!(cache.tail().stats().duplicate_messages, 2);

    let failures = server.await.unwrap();
    assert!(failures.is_empty(), "{failures:?}");
    let requests = requests.lock().unwrap();
    let paths: Vec<_> = requests
        .iter()
        .map(|request| request.path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            session_path,
            message_path,
            cursor_path,
            session_path,
            session_path,
            cursor_path
        ]
    );
}

#[tokio::test]
async fn session_directory_streaming_bounds_and_reports_oversized_sessions() {
    let huge_title = "x".repeat(300 * 1024);
    let huge = listed_session_json("devin-huge", 100).replacen(
        "\"status\":\"running\"",
        &format!("\"title\":\"{huge_title}\",\"status\":\"running\""),
        1,
    );
    let page = format!(
        r#"{{"items":[{},{}],"has_next_page":false,"end_cursor":null}}"#,
        huge,
        listed_session_json("devin-small", 101)
    );
    let sessions_path = "/v3/organizations/org-test/sessions?first=200";
    let (base, _requests, server) = start_server(vec![Route {
        method: "GET",
        path: sessions_path.into(),
        status: 200,
        body: page,
    }])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();
    let mut state = SessionsSyncState::default();
    let mut seen = Vec::new();
    let stats = client
        .scan_changed_sessions(&SessionsQuery::default(), &mut state, |session| {
            seen.push(session.session_id);
        })
        .await
        .unwrap();
    assert_eq!(stats.sessions, 2);
    assert_eq!(stats.oversized_sessions, 1);
    assert_eq!(seen, ["devin-small"]);
    assert!(server.await.unwrap().is_empty());
}

#[tokio::test]
async fn fleet_sync_uses_directory_snapshots_without_per_worker_status_requests() {
    let sessions_path = "/v3/organizations/org-test/sessions?first=200&is_archived=false";
    let first_page = format!(
        r#"{{"items":[{},{}],"has_next_page":false,"end_cursor":null}}"#,
        listed_session_json("devin-one", 100),
        listed_session_json("devin-two", 100)
    );
    let changed_page = format!(
        r#"{{"items":[{}],"has_next_page":false,"end_cursor":null}}"#,
        listed_session_json("devin-one", 101)
    );
    let one_messages = format!(
        r#"{{"items":[{}],"has_next_page":false,"end_cursor":null,"total":null}}"#,
        message("one-e1", 1)
    );
    let two_messages = format!(
        r#"{{"items":[{}],"has_next_page":false,"end_cursor":null,"total":null}}"#,
        message("two-e1", 1)
    );
    let one_updated_messages = format!(
        r#"{{"items":[{},{}],"has_next_page":false,"end_cursor":null,"total":null}}"#,
        message("one-e1", 1),
        message("one-e2", 2)
    );
    let one_message_path = "/v3/organizations/org-test/sessions/devin-one/messages?first=200";
    let two_message_path = "/v3/organizations/org-test/sessions/devin-two/messages?first=200";
    let (base, requests, server) = start_server(vec![
        Route {
            method: "GET",
            path: sessions_path.into(),
            status: 200,
            body: first_page,
        },
        Route {
            method: "GET",
            path: one_message_path.into(),
            status: 200,
            body: one_messages,
        },
        Route {
            method: "GET",
            path: two_message_path.into(),
            status: 200,
            body: two_messages,
        },
        Route {
            method: "GET",
            path: "*".into(),
            status: 200,
            body: changed_page,
        },
        Route {
            method: "GET",
            path: one_message_path.into(),
            status: 200,
            body: one_updated_messages,
        },
    ])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();
    let backend = DevinCloudBackend::new(Some(client), Default::default());
    let mut state = SessionsSyncState::default();
    let mut directory = CloudSessionDirectory::default();
    let mut caches = CloudWorkerCacheSet::default();

    let first = backend
        .sync_fleet(
            &SessionsQuery::default(),
            &mut state,
            &mut directory,
            &mut caches,
            1,
        )
        .await
        .unwrap();
    assert_eq!(first.directory.sessions, 2);
    assert_eq!(first.transcripts.len(), 2);
    assert_eq!(caches.len(), 2);

    let second = backend
        .sync_fleet(
            &SessionsQuery::default(),
            &mut state,
            &mut directory,
            &mut caches,
            1,
        )
        .await
        .unwrap();
    assert_eq!(second.directory.sessions, 1);
    assert_eq!(second.transcripts.len(), 1);
    assert_eq!(&*second.transcripts[0].0, "devin-one");
    let cache = caches.get("devin-one").unwrap();
    let ids: Vec<_> = cache
        .tail()
        .messages()
        .map(|message| message.event_id.as_str())
        .collect();
    assert_eq!(ids, ["one-e1", "one-e2"]);
    assert_eq!(cache.tail().stats().duplicate_messages, 1);

    let failures = server.await.unwrap();
    assert!(failures.is_empty(), "{failures:?}");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 5);
    assert!(requests.iter().all(|request| request.path
        != "/v3/organizations/org-test/sessions/devin-one"
        && request.path != "/v3/organizations/org-test/sessions/devin-two"));
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.path == one_message_path)
            .count(),
        2
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.path == two_message_path)
            .count(),
        1
    );
}

#[tokio::test]
async fn transcript_sync_bounds_and_reports_oversized_message_objects() {
    let huge_message = "x".repeat(128 * 1024);
    let page = format!(
        r#"{{"items":[{{"event_id":"huge","source":"devin","message":"{huge_message}","created_at":1}},{}],"has_next_page":false,"end_cursor":null}}"#,
        message("small", 2)
    );
    let session_path = "/v3/organizations/org-test/sessions/devin-one";
    let message_path = "/v3/organizations/org-test/sessions/devin-one/messages?first=200";
    let (base, _requests, server) = start_server(vec![
        Route {
            method: "GET",
            path: session_path.into(),
            status: 200,
            body: session_json(10),
        },
        Route {
            method: "GET",
            path: message_path.into(),
            status: 200,
            body: page,
        },
    ])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();
    let mut cache = CloudWorkerCache::default();
    let outcome = client
        .poll_worker_tail("devin-one", &mut cache)
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        WorkerPollOutcome::Updated {
            oversized_items: 1,
            ..
        }
    ));
    let ids: Vec<_> = cache
        .tail()
        .messages()
        .map(|message| message.event_id.as_str())
        .collect();
    assert_eq!(ids, ["small"]);
    assert!(server.await.unwrap().is_empty());
}

#[tokio::test]
async fn fleet_sync_retries_transcripts_that_failed_or_were_cut_off() {
    let sessions_path = "/v3/organizations/org-test/sessions?first=200&is_archived=false";
    let cursor_path =
        "/v3/organizations/org-test/sessions?first=200&after=cursor-a&is_archived=false";
    let message_path = "/v3/organizations/org-test/sessions/devin-one/messages?first=200";
    let first_page = format!(
        r#"{{"items":[{}],"has_next_page":true,"end_cursor":"cursor-a"}}"#,
        listed_session_json("devin-one", 100)
    );
    let complete_page = format!(
        r#"{{"items":[{}],"has_next_page":false,"end_cursor":null}}"#,
        listed_session_json("devin-one", 100)
    );
    let empty_page = r#"{"items":[],"has_next_page":false,"end_cursor":null}"#.to_owned();
    let messages = format!(
        r#"{{"items":[{}],"has_next_page":false,"end_cursor":null,"total":null}}"#,
        message("e1", 1)
    );
    let (base, _requests, server) = start_server(vec![
        Route {
            method: "GET",
            path: sessions_path.into(),
            status: 200,
            body: first_page,
        },
        Route {
            method: "GET",
            path: cursor_path.into(),
            status: 500,
            body: r#"{"title":"scan failed"}"#.into(),
        },
        Route {
            method: "GET",
            path: sessions_path.into(),
            status: 200,
            body: complete_page,
        },
        Route {
            method: "GET",
            path: message_path.into(),
            status: 500,
            body: r#"{"title":"transcript failed"}"#.into(),
        },
        Route {
            method: "GET",
            path: "*".into(),
            status: 200,
            body: empty_page,
        },
        Route {
            method: "GET",
            path: message_path.into(),
            status: 200,
            body: messages,
        },
    ])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();
    let backend = DevinCloudBackend::new(Some(client), Default::default());
    let mut state = SessionsSyncState::default();
    let mut directory = CloudSessionDirectory::default();
    let mut caches = CloudWorkerCacheSet::default();

    assert!(
        backend
            .sync_fleet(
                &SessionsQuery::default(),
                &mut state,
                &mut directory,
                &mut caches,
                1,
            )
            .await
            .is_err()
    );
    let recovered_scan = backend
        .sync_fleet(
            &SessionsQuery::default(),
            &mut state,
            &mut directory,
            &mut caches,
            1,
        )
        .await
        .unwrap();
    assert_eq!(recovered_scan.transcripts.len(), 1);
    assert!(recovered_scan.transcripts[0].1.is_err());

    let retried = backend
        .sync_fleet(
            &SessionsQuery::default(),
            &mut state,
            &mut directory,
            &mut caches,
            1,
        )
        .await
        .unwrap();
    assert_eq!(retried.transcripts.len(), 1);
    assert!(matches!(
        retried.transcripts[0].1,
        Ok(WorkerPollOutcome::Updated { .. })
    ));
    assert_eq!(caches.get("devin-one").unwrap().tail().len(), 1);
    let failures = server.await.unwrap();
    assert!(failures.is_empty(), "{failures:?}");
}

#[tokio::test]
async fn fleet_sync_evicts_archived_workers_without_transcript_requests() {
    let sessions_path = "/v3/organizations/org-test/sessions?first=200&is_archived=false";
    let message_path = "/v3/organizations/org-test/sessions/devin-one/messages?first=200";
    let running = listed_session_json("devin-one", 100);
    let archived = running.replace("\"is_archived\":false", "\"is_archived\":true");
    let first_page = format!(r#"{{"items":[{running}],"has_next_page":false,"end_cursor":null}}"#);
    let archive_page =
        format!(r#"{{"items":[{archived}],"has_next_page":false,"end_cursor":null}}"#);
    let messages = format!(
        r#"{{"items":[{}],"has_next_page":false,"end_cursor":null,"total":null}}"#,
        message("e1", 1)
    );
    let (base, requests, server) = start_server(vec![
        Route {
            method: "GET",
            path: sessions_path.into(),
            status: 200,
            body: first_page,
        },
        Route {
            method: "GET",
            path: message_path.into(),
            status: 200,
            body: messages,
        },
        Route {
            method: "GET",
            path: "*".into(),
            status: 200,
            body: archive_page,
        },
    ])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();
    let backend = DevinCloudBackend::new(Some(client), Default::default());
    let mut state = SessionsSyncState::default();
    let mut directory = CloudSessionDirectory::default();
    let mut caches = CloudWorkerCacheSet::default();

    backend
        .sync_fleet(
            &SessionsQuery::default(),
            &mut state,
            &mut directory,
            &mut caches,
            1,
        )
        .await
        .unwrap();
    assert_eq!(caches.len(), 1);
    let archived = backend
        .sync_fleet(
            &SessionsQuery::default(),
            &mut state,
            &mut directory,
            &mut caches,
            1,
        )
        .await
        .unwrap();
    assert!(archived.transcripts.is_empty());
    assert!(directory.is_empty());
    assert!(caches.is_empty());
    let failures = server.await.unwrap();
    assert!(failures.is_empty(), "{failures:?}");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].path.contains("is_archived=false"));
    assert!(!requests[2].path.contains("is_archived="));
}

#[tokio::test]
async fn fleet_driver_tracks_spawned_workers_before_directory_indexing() {
    let sessions_path = "/v3/organizations/org-test/sessions";
    let initial_scan_path = "/v3/organizations/org-test/sessions?first=200&is_archived=false";
    let message_path = "/v3/organizations/org-test/sessions/devin-one/messages?first=200";
    let empty_page = r#"{"items":[],"has_next_page":false,"end_cursor":null}"#.to_owned();
    let messages = format!(
        r#"{{"items":[{}],"has_next_page":false,"end_cursor":null,"total":null}}"#,
        message("e1", 1)
    );
    let (base, _requests, server) = start_server(vec![
        Route {
            method: "POST",
            path: sessions_path.into(),
            status: 200,
            body: session_json(100),
        },
        Route {
            method: "GET",
            path: initial_scan_path.into(),
            status: 200,
            body: empty_page,
        },
        Route {
            method: "GET",
            path: message_path.into(),
            status: 200,
            body: messages,
        },
    ])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();
    let backend = DevinCloudBackend::new(Some(client), Default::default());
    let mut driver = CloudFleetDriver::new(backend, SessionsQuery::default()).with_max_in_flight(1);

    let spawn = driver.spawn_prompt("fix the flaky test").await.unwrap();
    assert_eq!(spawn.session_id(), Some("devin-one"));
    assert_eq!(driver.workers().count(), 1);
    assert_eq!(
        driver
            .cache("devin-one")
            .and_then(|cache| cache.status())
            .map(|snapshot| snapshot.updated_at),
        Some(100)
    );

    let sync = driver.sync().await.unwrap();
    assert_eq!(sync.transcripts.len(), 1);
    assert!(matches!(
        sync.transcripts[0].1,
        Ok(WorkerPollOutcome::Updated { .. })
    ));
    assert_eq!(
        driver.cache("devin-one").unwrap().tail().len(),
        1,
        "spawned worker transcript should sync even before directory indexing"
    );
    let failures = server.await.unwrap();
    assert!(failures.is_empty(), "{failures:?}");
}

#[tokio::test]
async fn fleet_driver_configured_api_spawn_updates_projection() {
    let sessions_path = "/v3/organizations/org-test/sessions";
    let (base, requests, server) = start_server(vec![Route {
        method: "POST",
        path: sessions_path.into(),
        status: 200,
        body: session_json(100),
    }])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();
    let backend = DevinCloudBackend::new(Some(client), Default::default());
    let mut driver = CloudFleetDriver::new(backend, SessionsQuery::default());
    let mut request = CreateSessionRequest::new("fix the flaky test");
    request.title = Some("flaky test".into());
    request.tags = Some(vec!["orchestrated".into()]);
    request.max_acu_limit = Some(25);

    let session = driver.spawn_api_request(&request).await.unwrap();
    assert_eq!(session.session_id, "devin-one");
    assert_eq!(driver.workers().count(), 1);
    assert!(driver.cache("devin-one").is_some());
    let body = requests.lock().unwrap()[0].body.clone();
    assert!(body.contains("\"title\":\"flaky test\""));
    assert!(body.contains("\"max_acu_limit\":25"));
    let failures = server.await.unwrap();
    assert!(failures.is_empty(), "{failures:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn fleet_driver_reconciles_after_interactive_attach_exits() {
    use hl_engine::cloud::DevinCloudCli;
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let program = directory.path().join("mock-devin");
    std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
    let mut permissions = std::fs::metadata(&program).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&program, permissions).unwrap();

    let initial_scan_path = "/v3/organizations/org-test/sessions?first=200&is_archived=false";
    let message_path = "/v3/organizations/org-test/sessions/devin-one/messages?first=200";
    let directory_page = format!(
        r#"{{"items":[{}],"has_next_page":false,"end_cursor":null}}"#,
        listed_session_json("devin-one", 100)
    );
    let messages = format!(
        r#"{{"items":[{}],"has_next_page":false,"end_cursor":null,"total":null}}"#,
        message("e1", 1)
    );
    let (base, _requests, server) = start_server(vec![
        Route {
            method: "GET",
            path: initial_scan_path.into(),
            status: 200,
            body: directory_page,
        },
        Route {
            method: "GET",
            path: message_path.into(),
            status: 200,
            body: messages,
        },
    ])
    .await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();
    let cli = DevinCloudCli::new(&program);
    let backend = DevinCloudBackend::new(Some(client), cli);
    let mut driver = CloudFleetDriver::new(backend, SessionsQuery::default());

    let outcome = driver.attach_worker("devin-one").await.unwrap();
    assert!(outcome.success);
    assert_eq!(outcome.exit_code, Some(0));
    assert_eq!(driver.cache("devin-one").unwrap().tail().len(), 1);
    let failures = server.await.unwrap();
    assert!(failures.is_empty(), "{failures:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worker_polling_overlaps_independent_workers_with_bounded_concurrency() {
    const WORKERS: usize = 50;
    let delay = std::time::Duration::from_millis(20);
    let (base, server) = start_delayed_session_server(delay, WORKERS * 2).await;
    let client = DevinCloudApi::with_base_url(base, "org-test", "test-token").unwrap();
    let snapshot = WorkerStatusSnapshot {
        updated_at: 10,
        status: DevinSessionStatus::Running,
        status_detail: Some(DevinSessionStatusDetail::Working),
    };
    let mut caches: Vec<_> = (0..WORKERS)
        .map(|index| {
            let mut cache = CloudWorkerCache::default();
            assert!(cache.begin_session_sync(snapshot));
            cache.finish_message_sync();
            (format!("devin-{index}"), cache)
        })
        .collect();

    let sequential_start = std::time::Instant::now();
    for (session_id, cache) in &mut caches {
        let outcome = client.poll_worker_tail(session_id, cache).await.unwrap();
        assert!(matches!(outcome, WorkerPollOutcome::Unchanged { .. }));
    }
    let sequential = sequential_start.elapsed();

    let parallel_start = std::time::Instant::now();
    let outcomes = client
        .poll_workers_tail(
            caches
                .iter_mut()
                .map(|(session_id, cache)| (session_id.as_str(), cache)),
            WORKERS,
        )
        .await;
    let parallel = parallel_start.elapsed();
    assert_eq!(outcomes.len(), WORKERS);
    assert!(
        outcomes
            .iter()
            .all(|(_, outcome)| matches!(outcome, Ok(WorkerPollOutcome::Unchanged { .. })))
    );
    println!("sequential={sequential:?} parallel={parallel:?}");
    assert!(
        parallel < sequential / 2,
        "parallel polling took {parallel:?}, sequential took {sequential:?}"
    );
    server.await.unwrap();
}

#[test]
fn backend_constructs_attach_and_ssh_handoff_commands() {
    let backend = DevinCloudBackend::default();
    assert_eq!(
        backend.attach_command("devin-one").display_lossy(),
        "devin --cloud --resume devin-one"
    );
    assert_eq!(
        backend.ssh_command("devin-one", ["-N"]).display_lossy(),
        "devin ssh devin-one -N"
    );
}

#[test]
fn public_api_client_requires_https_except_loopback_tests() {
    assert!(api().org_id() == "org-test");
    assert!(DevinCloudApi::with_base_url("http://example.com", "org-test", "token").is_err());
    assert!(DevinCloudApi::with_base_url("http://127.0.0.1:1", "org-test", "token").is_ok());
}
