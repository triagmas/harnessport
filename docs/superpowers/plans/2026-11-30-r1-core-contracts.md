# R1 — Rust Core Contracts Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Создать минимальный переносимый Rust Core и проверяемый языково-независимый Plugin SDK contract без изменения работающего HarnessPort v0.1.0 и без нового UI.

**Architecture:** Отдельный Rust workspace рядом с неизменённым `daemon/`. Протокол как библиотека с versioned schemas, Core как registry/grants/events/plugin supervisor и минимальный локальный headless API, mock Engine Adapter как отдельный процесс. Реальные DSH/Pi/OpenCode/Codex интеграции — R3–R5, не эта фаза.

**Tech Stack:** Rust 2024 stable; Tokio для async/process; Serde/serde_json для wire; Axum для минимального HTTP/stream; SQLite (через `rusqlite` с bundled SQLite) исключительно для metadata/cursors; `schemars` для машинно-проверяемых JSON schemas. Точные версии зависимостей зафиксировать в `Cargo.lock` внутри Task 1 и показать в PR; никаких silent global installs.

**Spec:** `SPEC.md` §§2–7, 8, 11–13; `ROADMAP.md` R0–R1; `docs/adr/0001-v2-platform-boundaries.md`, `0002-core-language-options.md`, `0003-task-and-tools-scope.md`; правила `AGENTS.md`. Прежде чем исполнять план, перечитать эти документы **на утверждённой ветке**.

## Global Constraints

- Runtime v1 остаётся `0.1.0`: `daemon/src/server.mjs`, `dsh.mjs`, `web.mjs`, `transport.mjs`, `frontend/`, профили и тесты не удалять и не переписывать на R1.
- Только локальный loopback Core API; remote, новое UI и MCP tool provisioning **не** входят в R1. R1 предоставляет ToolCatalog, grants schemas, observed tool events; активное MCP — R7.
- Engine Adapters — отдельные процессы с versioned IPC; `sdkApi="1"` внутри пока **экспериментальный**, не публиковать как стабильный SDK до проверок R3/R4.
- Core не читает и не модифицирует native session JSONL/SQLite, credentials, DSH profiles и запущенные процессы пользователя. Для тестов использовать вымышленные IDs, temp dirs и mock adapter.
- Session identity включает `environmentId + installationId + nativeSessionId`. Task — один пользовательский запрос/запуск, не один model response; `requestId` нужен для корреляции/идемпотентности.
- Rust собирается отдельными артефактами для Windows/Linux/macOS; WSL — Linux variant. Не объявлять macOS PASS без реальной проверки на Mac.
- Все расширения прав — default deny и явное scoped grant; plugin process isolation **не** полноценный sandbox. Не передавать secrets в логи/fixtures.
- Каждый Task ниже — отдельный маленький PR/commit с тестовым red→green и записью реальных команд, exit codes и limitations. Не merge без разрешения владельца.

## Review Focus

1. **Коллизии IDs:** одинаковый native session ID в двух WSL/Windows environments не объединяется (Task 1, тест `identity`).
2. **Недоверенный IPC:** malformed JSON, превышение `1_048_576` bytes, неизвестная версия и завершение child не валят Core и возвращают типизированную ошибку (Task 4, тест `ipc_contract`).
3. **Перепутанные права:** grant другого environment/installation/session не позволяет tool, send или approval (Task 3, тест `grants`).
4. **Reconnect/повторный requestId:** повтор не отправляет prompt вторично и не удваивает events; потеря подписчика восстанавливается cursor (Tasks 5–6, тесты `event_replay`, `registry`).
5. **Приватность и сетевой доступ:** response/log не раскрывают native history/credentials, API не слушает внешний интерфейс, запрос без токена отклонён (Task 7, тест `local_api`).

---

## File Map (новые файлы, если задача не уточнила иначе)

| Путь | Ответственность |
|---|---|
| `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml` | Новый Rust workspace, зависимости/воспроизводимость; без замены Node v1 |
| `crates/harnessport-protocol/src/{lib,identity,capability,task,events,ipc,manifest,errors}.rs` и `src/bin/export_schema.rs` | Единственный владелец wire/domain types, validation и schemas |
| `crates/harnessport-protocol/tests/{identity,capability,events,manifest}.rs` | Контрактные схемы и identity invariants |
| `crates/harnessport-core/src/{lib,grants,event_log,registry,plugin_host,api}.rs` | Permission policy, event buffer, SQLite metadata, process supervision, headless API |
| `crates/harnessport-core/migrations/0001_init.sql` | Только реестр/курсоры, не полная история диалогов |
| `crates/harnessport-core/tests/{grants,event_replay,registry,ipc_contract,local_api}.rs` | Core behavior и failure modes |
| `crates/harnessportd/src/main.rs` | Отдельный dev/headless executable (только loopback) |
| `fixtures/mock-engine-adapter/index.mjs` | Внешний non-Rust mock adapter без доступа к установленным агентам |
| `sdk/schema/v1/` | Проверяемые JSON schemas, generated из Rust types, не ручные копии |

Расположение файлов выше — часть плана для ревью; не создавать все за один большой commit. Выделять файл только вместе с первой функцией/тестом, которым он нужен.

### Task 1: Rust workspace и стабильная адресация

**Files:** Create `Cargo.toml`, `rust-toolchain.toml`, `crates/harnessport-protocol/Cargo.toml`, `src/lib.rs`, `src/identity.rs`, `tests/identity.rs`; `Cargo.lock` создаётся Cargo.

**Interfaces:** `EnvironmentId(String)`; `HostOs = Windows | Linux | MacOs`; `EnvironmentKind = Host | WslDistro | Container`; `EnvironmentState = Online | Offline | Unknown`; `EnvironmentDescriptor { id: EnvironmentId, host_os: HostOs, kind: EnvironmentKind, locator: String, state: EnvironmentState }`; `EngineInstallationRef { environment_id: EnvironmentId, engine_id: String, installation_id: String }`; `SessionRef { installation: EngineInstallationRef, native_session_id: String, project_id: Option<String> }`. Все types поддерживают Serialize/Deserialize/Eq/Hash, IDs запрещают пустые строки. `SessionRef::identity_key() -> String` — однозначный length-prefixed key (не простая конкатенация с разделителем).

- [ ] **Step 1 (red):** `tests/identity.rs`: `session_identity_differs_between_environments` с одинаковыми `native_session_id="s1"` и разными `environment_id`; `rejects_empty_identity`; `identity_roundtrip_unicode`. Assert: unequal keys, typed error для пустого ID, JSON roundtrip равен исходному объекту.
- [ ] **Step 2:** `cargo test -p harnessport-protocol --test identity` → ожидаемый FAIL (нет crate/API/тесты красные).
- [ ] **Step 3:** создать Rust 2024 workspace и минимальные types/validation. Не трогать JS файлы. Переиспользовать один способ сериализации ID во всех crates.
- [ ] **Step 4:** `cargo test -p harnessport-protocol --test identity` → PASS; `cargo fmt --all -- --check` → exit 0. Зафиксировать версии `rustc`, `cargo` и lockfile.
- [ ] **Step 5:** commit `feat(core): add Rust protocol identity types`.

### Task 2: Capabilities, tools и typed errors

**Files:** Create `crates/harnessport-protocol/src/{capability,task,errors}.rs`, `tests/capability.rs`; modify `src/lib.rs`.

**Interfaces:** `Capability { name: String, supported: bool, reason: Option<String>, limits: Option<serde_json::Value> }`; `CapabilitySet::require(name: &str) -> Result<(), PortError>`; `PortError { code: ErrorCode, message: String }`; `ToolDescriptor { tool_id, owner_installation, capability, input_schema }`; `ToolGrantDescriptor { scope, tool_id, expires_at }` **только schema**, не tool execution. `TaskRef { task_id, request_id, session_ref }` с целью один run.

- [ ] **Step 1 (red):** `tests/capability.rs`: unsupported `session.send` → `UNSUPPORTED`; отказ в `tool.provide` без grant; JSON error `code="PERMISSION_REQUIRED"`; TaskRef не равен SessionRef и может ссылаться на ту же Session.
- [ ] **Step 2:** `cargo test -p harnessport-protocol --test capability` → FAIL.
- [ ] **Step 3:** реализовать capability/ToolCatalog/error types. `ErrorCode` обязан включать `NOT_INSTALLED`, `NOT_AUTHENTICATED`, `UNSUPPORTED`, `INCOMPATIBLE_VERSION`, `SESSION_NOT_FOUND`, `BUSY`, `DISCONNECTED`, `PERMISSION_REQUIRED`, `ENGINE_ERROR`.
- [ ] **Step 4:** тот же тест → PASS; выполнить `cargo fmt --all -- --check`.
- [ ] **Step 5:** commit `feat(protocol): add capabilities and tool catalog contracts`.

### Task 3: Scoped grants и default-deny policy

**Files:** Create `crates/harnessport-core/Cargo.toml`, `src/lib.rs`, `src/grants.rs`, `tests/grants.rs`.

**Interfaces:** `GrantScope { environment_id, installation_id: Option<String>, session_ref: Option<SessionRef>, task_id: Option<String> }`; `Grant { id, permission, scope, expires_at }`; `GrantStore::allows(&self, permission: &str, requested: &GrantScope, now: SystemTime) -> bool`; без wildcard host/filesystem/network по умолчанию.

- [ ] **Step 1 (red):** тест `no_grant_denies`, `another_environment_grant_denies`, `expired_grant_denies`, `exact_scope_allows`; assert false, false, false, true. Проверить, что `tool.observe` не эквивалентен `tool.provide`.
- [ ] **Step 2:** `cargo test -p harnessport-core --test grants` → FAIL.
- [ ] **Step 3:** реализовать минимальную in-memory проверку grant; операция выдачи прав пользователем **не** входит в автоматическое поведение R1.
- [ ] **Step 4:** тот же тест → PASS; `cargo clippy -p harnessport-core --all-targets -- -D warnings` → exit 0.
- [ ] **Step 5:** commit `feat(core): enforce scoped permission grants`.

### Task 4: Manifest/IPC и mock plugin process

**Files:** Create `crates/harnessport-protocol/src/{manifest,ipc}.rs`, `tests/manifest.rs`; `crates/harnessport-core/src/plugin_host.rs`, `tests/ipc_contract.rs`; `fixtures/mock-engine-adapter/index.mjs`.

**Interfaces:** `PluginManifest { id, kind, version, sdk_api, engine: Option<String>, entry, permissions }`; `IpcRequest { protocol_version: u32, id, method, params, scope }`; `IpcResponse { protocol_version, id, result: Option<Value>, error: Option<PortError> }`; `PluginHost::spawn(manifest, allowed_scope) -> Result<PluginHandle, PortError>`; `PluginHandle::request(method, params, request_id) -> Result<Value, PortError>`; `PluginHandle::dispose()` закрывает **свой child**, не native agent. Framing: одна UTF-8 JSON-строка на сообщение, максимум `1_048_576` байт, без shell-конкатенации.

- [ ] **Step 1 (red):** `tests/manifest.rs`: wrong `sdkApi`/unknown permission отказ; `tests/ipc_contract.rs`: mock `initialize`, `detect`, `getCapabilities`, `UNSUPPORTED`; invalid JSON, oversized line, unknown version, child exit и timeout возвращают typed error без panic/kill чужого PID.
- [ ] **Step 2:** `cargo test -p harnessport-protocol --test manifest` и `cargo test -p harnessport-core --test ipc_contract` → FAIL.
- [ ] **Step 3:** написать минимальный stdio host с bounded reader, request correlation и child supervision; JS mock только отвечает на fixture requests, не импортирует реальный DSH и не читает `$HOME`. При отсутствии Node пометить non-Rust fixture `BLOCKED`, не менять host.
- [ ] **Step 4:** оба теста → PASS; дополнительно проверить, что таймаут закрывает только собственные IPC ресурсы.
- [ ] **Step 5:** commit `feat(core): add language-neutral plugin stdio protocol`.

### Task 5: Typed events, cursor/reconnect и idempotency

**Files:** Create `crates/harnessport-protocol/src/events.rs`, `tests/events.rs`; `crates/harnessport-core/src/event_log.rs`, `tests/event_replay.rs`.

**Interfaces:** `EventEnvelope { protocol_version: 1, event_id, stream_id, sequence: u64, timestamp: String /* RFC3339 UTC */, environment_id, installation_id, session_ref?, task_id?, payload: EventPayload }`; `EventPayload` typed variants для messages/tool calls/results/approvals/questions/task/session/error; `EventLog::append(event) -> Result<(), PortError>`; `EventLog::replay_after(stream_id, cursor) -> Vec<EventEnvelope>`; `RequestDeduper::record_once(environment_id, installation_id, request_id) -> bool`.

- [ ] **Step 1 (red):** `event_replay.rs`: два events с одинаковым `event_id` не дублируются, sequence монотонен **внутри** stream, cursor возвращает только следующие события; одинаковый `request_id` не разрешает вторую отправку в той же installation; одинаковый native ID из другой среды не смешивается.
- [ ] **Step 2:** `cargo test -p harnessport-core --test event_replay` → FAIL.
- [ ] **Step 3:** реализовать bounded in-memory event buffer и request deduper без записи private message bodies на диск. Disconnect подписчика не завершает Task и не вызывает автоматический resend.
- [ ] **Step 4:** тест → PASS; `cargo test -p harnessport-protocol --test events` → PASS.
- [ ] **Step 5:** commit `feat(core): add typed event replay and request dedupe`.

### Task 6: Metadata registry и persistence

**Files:** Create `crates/harnessport-core/src/registry.rs`, `migrations/0001_init.sql`, `tests/registry.rs`.

**Interfaces:** `Registry::open(path: &Path) -> Result<Registry, PortError>`; `Registry::upsert_environment(&EnvironmentDescriptor) -> Result<(), PortError>`, `upsert_installation(&EngineInstallationRef) -> Result<(), PortError>`, `upsert_session_ref(&SessionRef) -> Result<(), PortError>`, `list_sessions(&EnvironmentId) -> Result<Vec<SessionRef>, PortError>` и `get_cursor(&str) -> Result<Option<u64>, PortError>`. SQLite stores только IDs, paths, versions, statuses, cursors, grants metadata; **не** messages/credentials/tokens.

- [ ] **Step 1 (red):** `tests/registry.rs`: temp SQLite roundtrip restart; одноимённые sessions из двух environments остаются разными; `PRAGMA`/schema не содержат таблиц для plaintext messages/secrets; неизвестная schema version даёт `INCOMPATIBLE_VERSION`, не destructive migrate.
- [ ] **Step 2:** `cargo test -p harnessport-core --test registry` → FAIL.
- [ ] **Step 3:** создать минимальные migrations/registry; не затрагивать `~/.dsh`/native files; SQLite операции не блокируют async runtime thread (обернуть blocking store на границе сервиса).
- [ ] **Step 4:** тест → PASS; повторный старт с тем же temp DB → PASS.
- [ ] **Step 5:** commit `feat(core): persist scoped registry metadata`.

### Task 7: Минимальный loopback headless API и R1 gate

**Files:** Create `crates/harnessport-core/src/api.rs`, `tests/local_api.rs`, `crates/harnessportd/Cargo.toml`, `src/main.rs`; `crates/harnessport-protocol/src/bin/export_schema.rs`, `sdk/schema/v1/` + schema snapshot test; modify workspace manifest.

**Interfaces:** `build_router(state: CoreState) -> Router`; local endpoints `GET /v1/health`, `/v1/environments`, `/v1/capabilities`, `/v1/events?stream_id=&cursor=`; API read-only для R1 mock. `harnessportd --bind 127.0.0.1:41801 --state <explicit-temp-dir>` dev mode; все endpoints кроме health требуют bearer token, созданный `CoreAuth::load_or_create(state_dir: &Path) -> Result<CoreAuth, PortError>` (32 криптографически случайных байта, отдельный state/token файл, `0600` на Unix, user-only ACL на Windows, без вывода токена в argv/log). No public bind. Binary `cargo run -p harnessport-protocol --bin export_schema -- sdk/schema/v1` генерирует schema snapshots без runtime secrets.

- [ ] **Step 1 (red):** `tests/local_api.rs`: unauthorized `401`, token authorised `200`, bind `0.0.0.0` rejected, environment/session чужого scope `403`, event replay order, token file создан с owner-only правами, существующий небезопасный файл токена отвергнут, token/credentials не встречаются в JSON/diagnostic log; schema snapshot diff тест выявляет несовместимое изменение.
- [ ] **Step 2:** `cargo test -p harnessport-core --test local_api` → FAIL.
- [ ] **Step 3:** реализовать Axum router и mock-backed CoreState, schema export. Не обслуживать legacy frontend/другие engines, не открывать remote.
- [ ] **Step 4:** `cargo test --workspace` → PASS; `cargo fmt --all -- --check` → PASS; `cargo clippy --workspace --all-targets -- -D warnings` → PASS. `node daemon/test/upstream-key.mjs` и `node daemon/test/catalog.mjs` запускать только в безопасной изолированной тестовой среде; документировать фактический результат, не переносить исторический PASS автоматически.
- [ ] **Step 5:** записать R1 evidence: OS, `rustc -V`, `cargo -V`, команды/exit codes, mock adapter response, ошибки/reconnect, список `UNSUPPORTED`; commit `feat(core): expose local mock-backed API`.

## R1 Gate и handoff к R2

- [ ] В отдельном PR: весь new Rust workspace, тесты, schemas и mock adapter; **нет** изменений `daemon/`, `frontend/`, реальных native sessions или profiles.
- [ ] С независимым mock adapter доказаны discovery/capability, events/cursor/reconnect, typed errors/unsupported, process exit, default-deny grants.
- [ ] Не заявлять стабильный public SDK, реальное live attach, работающий DSH adapter или готовую Windows/macOS упаковку. Это R3–R9.
- [ ] Владелец проверил доказательства и **отдельно разрешил** переход к R2. Следующий план: [`2026-11-30-r2-environment-connectors.md`](2026-11-30-r2-environment-connectors.md).

**Approval (2026-11-30):** владелец утвердил планы R1/R2 и отдельно разрешил R1 по варианту 2 (один исполнитель, итоговое ревью), см. [Issue #2](https://github.com/triagmas/harnessport/issues/2). **Execution status (2026-11-30):** реализовано в ветке
`impl/r1-core-contracts` (отдельный PR, база — документная ветка); окружение —
WSL2/Ubuntu 26.04, rustc/cargo 1.100.1, установлен rustup локально в `~/.cargo`.
Свидетельства: [`docs/reviews/2026-11-30-r1-evidence.md`](../../reviews/2026-11-30-r1-evidence.md).
R1 gate ожидает проверки владельцем; merge и R2 **не** разрешены.
