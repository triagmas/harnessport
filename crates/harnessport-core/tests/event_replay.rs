//! Типизированные события, dedupe по eventId и cursor-gap (R1.5/B1).

use harnessport_core::events::{EventLog, RequestLedger};
use harnessport_protocol::errors::ErrorCode;
use harnessport_protocol::events::{EVENT_PROTOCOL_VERSION, EventEnvelope, EventPayload};
use harnessport_protocol::identity::EnvironmentId;

fn environment(id: &str) -> EnvironmentId {
    EnvironmentId::new(id).expect("id")
}

fn event(task_id: &str, state: &str) -> EventEnvelope {
    EventEnvelope::new(
        environment("env-a"),
        EventPayload::Task {
            task_id: task_id.to_string(),
            state: state.to_string(),
        },
    )
    .with_task(task_id)
}

#[test]
fn append_assigns_monotonic_sequence_and_version() {
    let mut log = EventLog::new(100);
    log.append(event("task-1", "new")).expect("первое");
    let second = log.append(event("task-2", "new")).expect("второе");
    assert!(second, "не дубликат");
    assert_eq!(log.len(), 2);

    let events = log.replay_after(0).expect("replay");
    assert_eq!(events.len(), 2);
    assert!(events[1].sequence > events[0].sequence);
    assert_eq!(events[0].protocol_version, EVENT_PROTOCOL_VERSION);
    assert_eq!(events[0].stream_id, "core");
    assert!(!events[0].timestamp.is_empty(), "время заполнено");
    assert_eq!(
        events[0].environment_id.as_str(),
        "env-a",
        "событие несёт область окружения"
    );
}

#[test]
fn duplicate_event_id_is_not_appended() {
    let mut log = EventLog::new(100);
    let mut first = event("task-1", "new");
    first.event_id = "evt-fixed".to_string();
    assert!(log.append(first.clone()).expect("первое"), "первая запись");
    assert!(!log.append(first).expect("повтор"), "дубликат не пишется");
    assert_eq!(log.len(), 1);
    assert_eq!(log.latest_sequence(), 1, "sequence не расходуется");
}

#[test]
fn replay_from_cursor_returns_only_new() {
    let mut log = EventLog::new(100);
    log.append(event("task-1", "new")).expect("1");
    let second = log.append(event("task-1", "running")).expect("2");
    log.append(event("task-1", "done")).expect("3");
    assert!(second);

    let first_cursor = 1;
    let events = log.replay_after(first_cursor).expect("replay");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].sequence, 2);

    // Повтор с последнего курсора ничего не дублирует.
    let again = log.replay_after(3).expect("replay");
    assert!(again.is_empty());
}

#[test]
fn cursor_gap_is_typed_error() {
    let mut log = EventLog::new(2);
    log.append(event("task-1", "a")).expect("1");
    log.append(event("task-2", "b")).expect("2");
    log.append(event("task-3", "c")).expect("3"); // вытесняет sequence=1

    let error = log.replay_after(0).expect_err("история потеряна");
    assert_eq!(error.code, ErrorCode::CursorGap);
    assert!(
        error.message.contains("пересинхронизация"),
        "{}",
        error.message
    );

    // Курсор на границе доступного окна — уже не gap.
    let events = log.replay_after(1).expect("replay с границы");
    assert_eq!(events.len(), 2);
}

#[test]
fn bounded_log_drops_old_events_but_keeps_consistent_cursor() {
    let mut log = EventLog::new(2);
    log.append(event("a", "1")).expect("1");
    log.append(event("b", "2")).expect("2");
    log.append(event("c", "3")).expect("3");
    assert_eq!(log.len(), 2);
    assert_eq!(log.oldest_sequence(), Some(2));
    let events = log.replay_after(1).expect("окно доступно");
    assert_eq!(events.len(), 2);
    assert_eq!(events.last().map(|item| item.sequence), Some(3));
}

#[test]
fn duplicate_request_id_is_rejected() {
    let mut ledger = RequestLedger::new();
    assert!(ledger.claim("request-1"), "первый запрос принимается");
    assert!(!ledger.claim("request-1"), "повтор отклоняется");
    assert!(ledger.claim("request-2"), "другой запрос принимается");
}

#[test]
fn event_serializes_with_typed_payload_and_scope() {
    let mut log = EventLog::new(10);
    log.append(event("task-7", "running")).expect("append");
    let envelope = log.replay_after(0).expect("replay").remove(0);
    let json = serde_json::to_string(&envelope).expect("сериализация");
    assert!(json.contains("\"protocol_version\":1"), "{json}");
    assert!(json.contains("\"task_id\":\"task-7\""), "{json}");
    assert!(json.contains("\"type\":\"task\""), "{json}");
    let restored: EventEnvelope = serde_json::from_str(&json).expect("десериализация");
    assert_eq!(restored.payload, envelope.payload);
}

#[test]
fn request_scope_key_keeps_field_boundaries() {
    use harnessport_core::events::request_scope_key;
    // Без префикса длины эти две области дали бы один ключ.
    let left = request_scope_key("env", "a|b", "c");
    let right = request_scope_key("env", "a", "b|c");
    assert_ne!(left, right, "границы полей должны сохраняться");
    // Точный повтор — тот же ключ.
    assert_eq!(left, request_scope_key("env", "a|b", "c"));
}

#[test]
fn cursor_at_u64_max_does_not_overflow() {
    let mut log = EventLog::new(10);
    log.append(event("a", "1")).expect("append");
    let events = log.replay_after(u64::MAX).expect("без переполнения");
    assert!(events.is_empty(), "после максимального cursor событий нет");
}
