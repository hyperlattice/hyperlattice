//! What must hold for any message, not only for the examples in the other tests: a message
//! survives the trip, and a cut or damaged one is refused instead of ending the process.

use bytes::Bytes;
use hl_mux::journal::{EventJournal, EventJournalOptions};
use hl_mux::model::{Event, PaneId, PaneStatus, Rect};
use hl_mux::render::*;
use hl_mux::wire::*;
use proptest::collection::vec;
use proptest::prelude::*;

fn status() -> impl Strategy<Value = PaneStatus> {
    prop_oneof![
        Just(PaneStatus::Running),
        Just(PaneStatus::Closed),
        any::<i32>().prop_map(PaneStatus::Exited)
    ]
}

/// What a pane's status is in a snapshot, which says that a program ended but not how. Its
/// exit code comes with the list of panes.
fn shown() -> impl Strategy<Value = PaneStatus> {
    status().prop_map(|status| match status {
        PaneStatus::Exited(_) => PaneStatus::Exited(0),
        other => other,
    })
}

fn bytes(most: usize) -> impl Strategy<Value = Bytes> {
    vec(any::<u8>(), 0..most).prop_map(Bytes::from)
}

prop_compose! {
    fn pane()(
        id in "pane:[a-zé]{0,6}",
        place in any::<(u16, u16, u16, u16)>(),
        status in shown(),
        cursor in any::<(u16, u16, bool, bool, bool)>(),
        rows in vec(bytes(6), 0..5),
    ) -> SnapshotPane {
        SnapshotPane {
            id: id.parse().unwrap(),
            rect: Rect { x: place.0, y: place.1, cols: place.2, rows: place.3 },
            focused: cursor.2,
            status,
            cursor_row: cursor.0,
            cursor_col: cursor.1,
            cursor_visible: cursor.3,
            input_locked: cursor.4,
            rows,
        }
    }
}

prop_compose! {
    fn snapshot()(
        revision in any::<u64>(),
        size in any::<(u16, u16)>(),
        labels in (".{0,8}", ".{0,8}"),
        panes in vec(pane(), 0..4),
    ) -> Snapshot {
        Snapshot {
            revision,
            cols: size.0,
            rows: size.1,
            session_label: labels.0,
            window_label: labels.1,
            panes,
        }
    }
}

/// A snapshot, and a later one with the same panes. Rows move, change or stay.
fn update() -> impl Strategy<Value = (Snapshot, Snapshot)> {
    (
        snapshot(),
        any::<u64>(),
        vec((any::<u8>(), bytes(6)), 20),
        shown(),
    )
        .prop_map(|(before, revision, edits, status)| {
            let mut after = before.clone();
            after.revision = revision;
            let mut edits = edits.into_iter();
            for pane in &mut after.panes {
                pane.status = status.clone();
                pane.cursor_row = pane.cursor_row.wrapping_add(1);
                let old = pane.rows.clone();
                for row in &mut pane.rows {
                    let Some((pick, new)) = edits.next() else {
                        break;
                    };
                    match pick % 3 {
                        0 => {}
                        1 => *row = old[usize::from(pick) % old.len()].clone(),
                        _ => *row = new,
                    }
                }
            }
            (before, after)
        })
}

fn event(kind: &str) -> Event {
    Event {
        sequence: 0,
        at: chrono::DateTime::UNIX_EPOCH,
        kind: kind.into(),
        session: None,
        window: None,
        pane: None,
        data: serde_json::json!({}),
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..Default::default() })]

    #[test]
    fn snapshots_survive_the_trip(snapshot in snapshot()) {
        let sent = encode_snapshot(&snapshot);
        let read = decode_snapshot(&sent).expect("a whole snapshot is readable");
        prop_assert_eq!(format!("{read:?}"), format!("{snapshot:?}"));
        prop_assert_eq!(decode_snapshot_lz4(&compress_encoded_snapshot(&sent)), Some(sent.clone()));
        // A snapshot that would not get smaller is sent as it is.
        if let Some(small) = compress_encoded_snapshot_zstd(&sent) {
            prop_assert_eq!(decode_snapshot_zstd(&small), Some(sent));
        }
    }

    #[test]
    fn a_delta_leads_to_the_same_snapshot((before, after) in update()) {
        let delta = encode_snapshot_delta(&before, &after).expect("the panes are the same");
        let read = apply_snapshot_delta(&before, &delta).expect("a whole delta is readable");
        prop_assert_eq!(format!("{read:?}"), format!("{after:?}"));
    }

    #[test]
    fn cut_snapshots_are_refused((before, after) in update()) {
        let whole = encode_snapshot(&after);
        for end in 0..whole.len() {
            prop_assert!(decode_snapshot(&whole[..end]).is_none());
        }
        let delta = encode_snapshot_delta(&before, &after).unwrap();
        for end in 0..delta.len() {
            prop_assert!(apply_snapshot_delta(&before, &delta[..end]).is_none());
        }
    }

    #[test]
    fn damaged_messages_do_not_panic(
        (before, after) in update(),
        damage in vec((any::<prop::sample::Index>(), any::<u8>()), 1..6),
        noise in bytes(80),
    ) {
        let hit = |message: Bytes| {
            let mut message = message.to_vec();
            for (at, byte) in &damage {
                let at = at.index(message.len());
                message[at] = *byte;
            }
            message
        };
        let _ = decode_snapshot(&hit(encode_snapshot(&after)));
        let _ = apply_snapshot_delta(&before, &hit(encode_snapshot_delta(&before, &after).unwrap()));
        let _ = decode_input(&noise);
        let _ = decode_input_v2(&noise);
        let _ = decode_output_seq(&noise);
        let _ = decode_output_stream(&noise);
        let _ = decode_stream_response(&noise);
        let _ = decode_node_status_response(&noise);
        let _ = decode_event_batch_zstd(&noise);
        let _ = decode_event_batch_zstd(&zstd::bulk::compress(&noise, 1).unwrap());
    }

    #[test]
    fn input_and_output_survive_the_trip(
        id in "pane:[a-zé]{0,9}", first in any::<u64>(), second in any::<u64>(), data in bytes(64),
    ) {
        let pane: PaneId = id.parse().unwrap();
        let sent = encode_input(&pane, &data);
        prop_assert_eq!(decode_input(&sent), Some((id.as_str(), data.clone())));
        let sent = encode_output_seq(&pane, first, &data);
        prop_assert_eq!(decode_output_seq(&sent), Some((id.as_str(), first, data.clone())));
        prop_assert_eq!(
            decode_output_stream(&encode_output_stream(first, second, &data)),
            Some((first, second, data.clone()))
        );
        prop_assert_eq!(
            decode_input_v2(&encode_input_v2(first, second, &data)),
            Some((first, second, data))
        );
        prop_assert_eq!(decode_input_ack(&encode_input_ack(first)), Some(first));
    }

    /// The flag that says whether a stream goes on from the last one was once lost here.
    #[test]
    fn stream_responses_survive_the_trip(
        status in status(),
        numbers in any::<(u64, u64, u64, Option<u64>)>(),
        flags in any::<(bool, bool, bool)>(),
        encoding in prop_oneof![Just(None), Just(Some("zstd")), Just(Some("lz4"))],
        data in bytes(64),
    ) {
        let result = CaptureResult {
            pane: "pane:1".parse().unwrap(),
            bytes_base64: String::new(),
            binary: true,
            binary_bytes: Some(data),
            encoding: encoding.map(str::to_owned),
            status,
            revision: format!("stream-binary:{}", numbers.1),
            unchanged: false,
            output_offset: Some(numbers.1),
            output_delta: flags.0,
            available_from: Some(numbers.2),
            resumed: flags.1,
            scrollback_complete: flags.2,
            scrollback_generation: numbers.3,
        };
        let frame = encode_stream_response_with_metadata(numbers.0, &result, true).unwrap();
        let (request, read) = decode_stream_response(&frame.payload).unwrap();
        prop_assert_eq!(request, numbers.0);
        prop_assert_eq!(format!("{read:?}"), format!("{result:?}"));
        for end in 0..frame.payload.len() {
            prop_assert!(decode_stream_response(&frame.payload.slice(..end)).is_none());
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, failure_persistence: None, ..Default::default() })]

    /// Cursors were once reused after the journal was lost, and events sent twice after a lag.
    #[test]
    fn a_reader_sees_each_event_once_and_in_order(
        steps in vec((1..30usize, any::<bool>(), any::<bool>()), 1..12),
        capacity in 8..60usize,
    ) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("events.jsonl");
        let options = EventJournalOptions { capacity_events: capacity, ..Default::default() };
        let mut journal = EventJournal::open_with_options(&path, options);
        let mut seen = 0;
        let mut sent = 0;
        for (count, reopen, sync) in steps {
            for _ in 0..count {
                let (event, _) = journal.publish(event("test")).unwrap();
                sent += 1;
                prop_assert_eq!(event.sequence, sent);
            }
            if reopen {
                let id = journal.id().to_owned();
                drop(journal);
                journal = EventJournal::open_with_options(&path, options);
                prop_assert_eq!(journal.id(), id);
                prop_assert_eq!(journal.latest_sequence(), sent);
            }
            if sync {
                let page = journal.sync_after(seen);
                let got: Vec<u64> = page.entries.iter().map(|entry| entry.sequence).collect();
                // Whatever is missing is reported as a reset.
                let first = if page.reset { page.oldest_sequence } else { seen + 1 };
                prop_assert_eq!(got, (first..=sent).collect::<Vec<_>>());
                prop_assert_eq!(page.reset, seen + 1 < page.oldest_sequence);
                seen = sent;
            }
        }
    }

    #[test]
    fn event_batches_survive_the_trip(count in prop_oneof![0..40usize, 1000..1100usize]) {
        let frames: Vec<Frame> = (0..count)
            .map(|n| Frame::json(FRAME_EVENT, &serde_json::json!({ "n": n })).unwrap())
            .collect();
        // A batch that nobody could read must not be sent.
        if let Ok(batch) = encode_event_batch_zstd(&frames) {
            let read = decode_event_batch_zstd(&batch.payload).expect("a sent batch is readable");
            prop_assert_eq!(read.len(), count);
            prop_assert!(read.iter().zip(&frames).all(|(a, b)| a.payload == b.payload));
        }
    }
}
