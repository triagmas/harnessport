//! Журнал типизированных событий: dedupe по eventId, cursor и gap (R1.5/B1).
//!
//! Подписчик хранит `sequence` последнего полученного события. Если запрошенный
//! cursor указывает на уже вытесненные события, журнал возвращает типизированную
//! ошибку [`ErrorCode::CursorGap`]: подписчик обязан пересинхронизироваться, а не
//! молча продолжить с дырой.

use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::events::EventEnvelope;
use std::collections::{HashSet, VecDeque};

/// Идентификатор общего потока событий Core.
pub const DEFAULT_STREAM_ID: &str = "core";

/// Ограниченный журнал событий одного потока.
#[derive(Debug, Clone)]
pub struct EventLog {
    stream_id: String,
    capacity: usize,
    events: VecDeque<EventEnvelope>,
    seen_ids: HashSet<String>,
    next_sequence: u64,
}

impl EventLog {
    /// Создаёт журнал с ограничением на число хранимых событий.
    pub fn new(capacity: usize) -> Self {
        Self {
            stream_id: DEFAULT_STREAM_ID.to_string(),
            capacity: capacity.max(1),
            events: VecDeque::new(),
            seen_ids: HashSet::new(),
            next_sequence: 1,
        }
    }

    /// Журнал с именованным потоком.
    pub fn with_stream(stream_id: impl Into<String>, capacity: usize) -> Self {
        let mut log = Self::new(capacity);
        log.stream_id = stream_id.into();
        log
    }

    /// Восстанавливает журнал после рестарта: `sequence` продолжается с
    /// сохранённого durable watermark, а не с 1. Это не даёт старому cursor
    /// получить молчаливо новый/пустой поток с переиспользованными номерами.
    pub fn resume(
        stream_id: impl Into<String>,
        capacity: usize,
        persisted_cursor: u64,
    ) -> Result<Self, PortError> {
        let next_sequence = persisted_cursor.checked_add(1).ok_or_else(|| {
            PortError::new(
                ErrorCode::EngineError,
                "сохранённый cursor watermark переполнен",
            )
        })?;
        let mut log = Self::with_stream(stream_id, capacity);
        log.next_sequence = next_sequence;
        Ok(log)
    }

    /// Меняет ёмкость, сохраняя sequence/watermark (используется тестами).
    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity.max(1);
        while self.events.len() > self.capacity {
            if let Some(evicted) = self.events.pop_front() {
                self.seen_ids.remove(&evicted.event_id);
            }
        }
    }

    /// Имя потока.
    pub fn stream_id(&self) -> &str {
        &self.stream_id
    }

    /// Сколько событий сейчас хранится.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Пуст ли журнал.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Самый старый доступный sequence.
    pub fn oldest_sequence(&self) -> Option<u64> {
        self.events.front().map(|event| event.sequence)
    }

    /// Самый новый sequence.
    pub fn latest_sequence(&self) -> u64 {
        self.next_sequence.saturating_sub(1)
    }

    /// Добавляет событие, выдавая `sequence`, `event_id`, `stream_id` и время.
    ///
    /// Возвращает `false`, если событие с таким `event_id` уже есть: повторно
    /// оно не записывается и sequence не расходуется.
    pub fn append(&mut self, envelope: EventEnvelope) -> Result<bool, PortError> {
        self.append_durable(envelope, |_| Ok(()))
    }

    /// Добавляет событие, но только после успешной durable фиксации его
    /// sequence (`persist`). При ошибке persist sequence не расходуется и
    /// событие в памяти не появляется.
    pub fn append_durable<F>(
        &mut self,
        mut envelope: EventEnvelope,
        persist: F,
    ) -> Result<bool, PortError>
    where
        F: FnOnce(u64) -> Result<(), PortError>,
    {
        if !envelope.event_id.is_empty() && self.seen_ids.contains(&envelope.event_id) {
            return Ok(false);
        }
        let sequence = self.next_sequence;
        let next_sequence = sequence
            .checked_add(1)
            .ok_or_else(|| PortError::new(ErrorCode::EngineError, "sequence событий переполнен"))?;
        persist(sequence)?;
        self.next_sequence = next_sequence;
        if envelope.event_id.is_empty() {
            envelope.event_id = format!("{}:{sequence}", self.stream_id);
        }
        envelope.sequence = sequence;
        envelope.stream_id = self.stream_id.clone();
        if envelope.timestamp.is_empty() {
            envelope.timestamp = now_rfc3339();
        }
        self.seen_ids.insert(envelope.event_id.clone());
        self.events.push_back(envelope);
        while self.events.len() > self.capacity {
            if let Some(evicted) = self.events.pop_front() {
                self.seen_ids.remove(&evicted.event_id);
            }
        }
        Ok(true)
    }

    /// Всё, что журнал ещё держит (окно после вытеснения), без проверки cursor.
    ///
    /// Нужно для scoped replay: при вытеснении отдаём уцелевшее окно и явный
    /// маркер gap, а не пустой ответ.
    pub fn retained(&self) -> Vec<EventEnvelope> {
        self.events.iter().cloned().collect()
    }

    /// События после `cursor` (не включая его).
    ///
    /// `CursorGap` — если запрошенный cursor старше самого старого доступного
    /// события: часть истории потеряна, нужен snapshot.
    pub fn replay_after(&self, cursor: u64) -> Result<Vec<EventEnvelope>, PortError> {
        let latest = self.latest_sequence();
        if cursor > latest {
            return Err(PortError::new(
                ErrorCode::CursorGap,
                format!(
                    "cursor {cursor} впереди известного sequence {latest}: нужна полная пересинхронизация"
                ),
            ));
        }
        match self.oldest_sequence() {
            Some(oldest) => {
                if cursor.saturating_add(1) < oldest {
                    return Err(PortError::new(
                        ErrorCode::CursorGap,
                        format!(
                            "cursor {cursor} старше доступного события {oldest}: нужна полная пересинхронизация"
                        ),
                    ));
                }
            }
            // После рестарта окно пустое, но watermark сохраняет, что события
            // до latest уже были. Курсор ниже watermark означал бы потерю
            // середины потока, а не «новых событий нет».
            None if cursor < latest => {
                return Err(PortError::new(
                    ErrorCode::CursorGap,
                    format!(
                        "история после cursor {cursor} недоступна до watermark {latest}: нужна полная пересинхронизация"
                    ),
                ));
            }
            None => {}
        }
        Ok(self
            .events
            .iter()
            .filter(|event| event.sequence > cursor)
            .cloned()
            .collect())
    }
}

/// Неоднозначный ключ области запроса: `environment|installation|request`.
///
/// Поля префиксованы длиной, иначе `"a|b"+"c"` и `"a"+"b|c"` дали бы один ключ,
/// и RAM-реестр отклонил бы два разных запроса, которые SQLite различает.
pub fn request_scope_key(environment_id: &str, installation_id: &str, request_id: &str) -> String {
    format!(
        "{}:{}|{}:{}|{}:{}",
        environment_id.len(),
        environment_id,
        installation_id.len(),
        installation_id,
        request_id.len(),
        request_id,
    )
}

/// Ключ области запроса с движком: `engine` входит в идентичность установки.
///
/// Без него dsh и pi с одним `installation_id` и одинаковым `requestId`
/// склеились бы, и второй реальный prompt не отправился бы.
pub fn request_scope_key_scoped(
    environment_id: &str,
    installation_id: &str,
    engine_id: &str,
    request_id: &str,
) -> String {
    format!(
        "{}:{}|{}:{}|{}:{}|{}:{}",
        environment_id.len(),
        environment_id,
        installation_id.len(),
        installation_id,
        engine_id.len(),
        engine_id,
        request_id.len(),
        request_id,
    )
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

    /// Снимает бронь (если запись не удалась на следующем уровне).
    pub fn release(&mut self, request_id: &str) -> bool {
        self.seen.remove(request_id)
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

/// Текущее время в RFC 3339 UTC (без внешних зависимостей).
pub(crate) fn now_rfc3339() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default();
    let days = seconds / 86_400;
    let time_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    let hour = time_of_day / 3_600;
    let minute = (time_of_day % 3_600) / 60;
    let second = time_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Гражданская дата из числа дней с 1970-01-01 (алгоритм Хиннанта).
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
