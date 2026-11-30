//! Поток событий, cursor и защита от повторов (R1.5).
//!
//! Подписчик после обрыва продолжает с cursor: события не теряются и не
//! дублируются. Повторный `requestId` не создаёт второй запрос.

use harnessport_core::events::{Event, EventLog, RequestLedger};

fn event(kind: &str, text: &str) -> Event {
    Event::new(kind, serde_json::json!({ "text": text }))
}

#[test]
fn append_assigns_monotonic_seq() {
    let mut log = EventLog::new(100);
    let first = log.append(event("task/created", "один"));
    let second = log.append(event("task/updated", "два"));
    assert!(second.seq > first.seq);
    assert_eq!(log.len(), 2);
}

#[test]
fn replay_from_cursor_returns_only_new() {
    let mut log = EventLog::new(100);
    let first = log.append(event("task/created", "один"));
    let second = log.append(event("task/updated", "два"));
    let third = log.append(event("task/finished", "три"));

    let (events, next_cursor) = log.since(first.seq, 10);
    assert_eq!(events.len(), 2, "только новые события");
    assert_eq!(events[0].seq, second.seq);
    assert_eq!(events[1].seq, third.seq);
    assert_eq!(next_cursor, third.seq);

    // Повторный запрос с тем же курсором не дублирует уже полученное.
    let (again, _) = log.since(next_cursor, 10);
    assert!(again.is_empty());
}

#[test]
fn lost_subscriber_recovers_by_cursor() {
    let mut log = EventLog::new(100);
    let first = log.append(event("task/created", "один"));
    // Подписчик «отключился»: события продолжают писаться.
    log.append(event("task/updated", "два"));
    let last = log.append(event("task/finished", "три"));

    // После reconnect подписчик просит всё после последнего виденного seq.
    let (missed, cursor) = log.since(first.seq, 100);
    assert_eq!(missed.len(), 2);
    assert_eq!(cursor, last.seq);
    assert_eq!(
        missed.last().and_then(|item| item.payload.get("text")),
        Some(&serde_json::json!("три"))
    );
}

#[test]
fn bounded_log_drops_old_events_but_keeps_cursor_flow() {
    let mut log = EventLog::new(2);
    log.append(event("a", "1"));
    log.append(event("b", "2"));
    let third = log.append(event("c", "3"));
    assert_eq!(log.len(), 2, "старое вытесняется");

    // Курсор до последнего события всё ещё даёт только доступное.
    let (events, cursor) = log.since(0, 100);
    assert_eq!(events.len(), 2);
    assert_eq!(cursor, third.seq);
}

#[test]
fn pagination_limit_is_respected() {
    let mut log = EventLog::new(100);
    for index in 0..5 {
        log.append(event("tick", &index.to_string()));
    }
    let (page, cursor) = log.since(0, 2);
    assert_eq!(page.len(), 2);
    let (rest, final_cursor) = log.since(cursor, 100);
    assert_eq!(rest.len(), 3);
    assert_eq!(final_cursor, 5);
}

#[test]
fn duplicate_request_id_is_rejected() {
    let mut ledger = RequestLedger::new();
    assert!(ledger.claim("request-1"), "первый запрос принимается");
    assert!(!ledger.claim("request-1"), "повтор отклоняется");
    assert!(ledger.claim("request-2"), "другой запрос принимается");
}

#[test]
fn event_serializes_with_type_field() {
    let item = event("task/created", "один");
    let json = serde_json::to_string(&item).expect("сериализация");
    assert!(json.contains("\"type\":\"task/created\""), "{json}");
    let restored: Event = serde_json::from_str(&json).expect("десериализация");
    assert_eq!(restored.kind, "task/created");
}
