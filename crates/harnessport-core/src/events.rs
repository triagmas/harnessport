//! Поток событий с cursor и защита от повторных запросов (R1.5).
//!
//! События нумеруются монотонно в пределах потока. Подписчик хранит `cursor` —
//! `seq` последнего полученного события — и после переподключения продолжает
//! с него: ни потерь, ни дублей. `requestId` защищает от повторной отправки
//! одного и того же запроса.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashSet, VecDeque};

/// Идентификатор общего потока событий Core.
pub const DEFAULT_STREAM_ID: &str = "core";

/// Событие Core API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Уникальный идентификатор события.
    pub event_id: String,
    /// Поток, к которому относится событие.
    pub stream_id: String,
    /// Монотонный номер в потоке (он же cursor).
    pub seq: u64,
    /// Время события в RFC 3339.
    pub at: String,
    /// Тип события, например `task/created`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Типизированная нагрузка.
    pub payload: Value,
}

impl Event {
    /// Создаёт событие без идентификатора и seq: их выдаст [`EventLog`].
    pub fn new(kind: impl Into<String>, payload: Value) -> Self {
        Self {
            event_id: String::new(),
            stream_id: DEFAULT_STREAM_ID.to_string(),
            seq: 0,
            at: String::new(),
            kind: kind.into(),
            payload,
        }
    }
}

/// Ограниченный журнал событий одного потока.
#[derive(Debug, Clone)]
pub struct EventLog {
    stream_id: String,
    capacity: usize,
    events: VecDeque<Event>,
    next_seq: u64,
}

impl EventLog {
    /// Создаёт журнал с ограничением на число хранимых событий.
    pub fn new(capacity: usize) -> Self {
        Self {
            stream_id: DEFAULT_STREAM_ID.to_string(),
            capacity: capacity.max(1),
            events: VecDeque::new(),
            next_seq: 1,
        }
    }

    /// Журнал с именованным потоком.
    pub fn with_stream(stream_id: impl Into<String>, capacity: usize) -> Self {
        let mut log = Self::new(capacity);
        log.stream_id = stream_id.into();
        log
    }

    /// Сколько событий сейчас хранится.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Пуст ли журнал.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Добавляет событие, выдавая ему `seq`, `event_id` и `stream_id`.
    pub fn append(&mut self, mut event: Event) -> Event {
        let seq = self.next_seq;
        self.next_seq += 1;
        event.seq = seq;
        event.stream_id = self.stream_id.clone();
        event.event_id = format!("{}:{seq}", self.stream_id);
        event.at = now_rfc3339();
        self.events.push_back(event.clone());
        while self.events.len() > self.capacity {
            self.events.pop_front();
        }
        event
    }

    /// События после `cursor` (не включая его), не больше `limit`.
    ///
    /// Возвращает следующее продолжение — `seq` последнего отданного события
    /// или исходный курсор, если ничего нового нет.
    pub fn since(&self, cursor: u64, limit: usize) -> (Vec<Event>, u64) {
        let limit = limit.max(1);
        let mut page = Vec::new();
        let mut next_cursor = cursor;
        for event in self.events.iter().filter(|item| item.seq > cursor) {
            if page.len() >= limit {
                break;
            }
            next_cursor = event.seq;
            page.push(event.clone());
        }
        (page, next_cursor)
    }
}

/// Защита от повторной отправки одного запроса.
#[derive(Debug, Clone, Default)]
pub struct RequestLedger {
    seen: HashSet<String>,
}

impl RequestLedger {
    /// Пустой реестр.
    pub fn new() -> Self {
        Self::default()
    }

    /// Пытается «забронировать» запрос: `true` — первый раз, `false` — повтор.
    pub fn claim(&mut self, request_id: &str) -> bool {
        self.seen.insert(request_id.to_string())
    }

    /// Уже был такой запрос?
    pub fn contains(&self, request_id: &str) -> bool {
        self.seen.contains(request_id)
    }

    /// Сколько запросов принято.
    pub fn len(&self) -> usize {
        self.seen.len()
    }

    /// Пуст ли реестр.
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

/// Текущее время в RFC 3339 (с точностью до секунд, без лишних зависимостей).
fn now_rfc3339() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default();
    // Формат совместим с `date -u +%Y-%m-%dT%H:%M:%SZ`.
    let days = seconds / 86_400;
    let time_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    let hour = time_of_day / 3_600;
    let minute = (time_of_day % 3_600) / 60;
    let second = time_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Гражданская дата из числа дней с 1970-01-01 (алгоритм Ховарда Хиннанта).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_position = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_position + 2) / 5 + 1) as u32;
    let month = if month_position < 10 {
        month_position + 3
    } else {
        month_position - 9
    } as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}
