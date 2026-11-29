# R2 — Environment Connectors Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Добавить к утверждённому Rust Core безопасное обнаружение локальных Windows/Linux/macOS/WSL environments и Docker/Podman runtimes/существующих контейнеров без изменения их состояния.

**Architecture:** R2 развивает Environment Layer поверх `harnessport-protocol`/`harnessport-core` контрактов R1. Общее ядро провайдера с fakeable CommandRunner, платформенные host/WSL connectors и отдельно runtime-provider adapters для локального Docker/Podman. `discover` всегда read-only; `connect`/`probe` запускаются только по подтверждённому запросу и не превращают external ресурсы в HarnessPort-owned.

**Tech Stack:** Rust 2024 stable; Tokio process/IPC; Serde JSON; approved Core protocol от R1; платформенные OS commands через argv (без shell), Cargo tests на реальных Windows/Linux/macOS где доступны. Для Docker CLI использовать структурированный JSON output, для Podman JSON array; команды и ограничения проверены по официальным Docker/Podman/WSL docs, но точные платформенные отличия требуют тестов.

**Spec:** `SPEC.md` §§2–5, 8, 11–13, `ROADMAP.md` R2a/R2b/R2c, ADR-0001/0002/0003, `AGENTS.md` и [R1 plan](2026-11-30-r1-core-contracts.md). **Нельзя начинать R2, пока R1 gate не принят владельцем.**

## Global Constraints

- R1 обеспечивает `EnvironmentId`, `EnvironmentDescriptor`, `EngineInstallationRef`, `SessionRef`, `PortError`, `GrantStore`, PluginHost/IPC. Не переписывать их на R2 без отдельного ADR/contract migration.
- Целевые локальные host OS: Windows, Linux, macOS; WSL = отдельный Linux environment с Windows-specific discovery/launcher. Docker/Podman — optional existing local runtimes, их отсутствие `NOT_INSTALLED`, не повод установки.
- **Пассивный discover** не запускает остановленный WSL или контейнер, не выполняет `docker exec`/`podman exec`, не запускает/останавливает engines и не изменяет native profiles, image, volumes, network или permissions.
- Выбор среды пользователем предшествует `connect`; отдельные scopes/permissions обязательны для process inspect, fs, exec и network. External container имеет `origin=external`, `control=observe`, без stop/remove.
- Обнаруженный engine image/name = `candidate`, **не** подтверждённый установленный agent и не native live attach. Семантика конкретного движка — Engine Adapter в R3–R5.
- Отдельные Core/Connector binaries для Windows/Linux/macOS/WSL; проверка на Mac обязательна до релиза V2. Нельзя выдавать cross-compilation за smoke test на реальном Mac.
- Никакого автоматического LAN/Internet scan и remote Docker context; remote подключения — R8b.
- Существующий DSH v1, `daemon/`, `frontend/`, `profiles/`, нативные сессии, Docker контейнеры и WSL установки не менять. Доказательства собирать в изолированном test env.

## Review Focus

1. **WSL stopped/UTF-16/localization:** Windows `discover` перечисляет остановленный distro без запуска, корректно обрабатывает UTF-16LE/BOM/CRLF и неизвестную локализованную строку статуса как `unknown` (Task 3).
2. **Пути/идентичность:** одноимённые Linux/WSL/Windows paths/containers не сливаются, а общие Docker endpoint под Windows/WSL не дублируются после доказанного совпадения (Tasks 1, 5).
3. **Нет неожиданных mutating calls:** `discover` не вызывает start/exec/create/remove ни для WSL, ни для контейнера; command runner spy подтверждает exact argv allowlist (Tasks 2, 3, 5).
4. **Метаданные с секретами:** сырые `docker inspect`/`env` и full host paths не попадают в Core event stream/log; только sanitized allowlisted fields (Task 5).
5. **Отказ/отключение:** отказ в разрешении или обрыв connector — typed status `offline`/`permission_required`, native agents и внешние контейнеры остаются живы (Tasks 4, 6).

---

## File Map

| Путь | Ответственность |
|---|---|
| `crates/harnessport-environments/Cargo.toml`, `src/lib.rs` | Общий контракт EnvironmentProvider/DiscoveryScope |
| `crates/harnessport-environments/src/{command,local,windows,wsl,linux,macos,paths}.rs` | Scoped OS discovery, command runner, WSL launcher, host paths |
| `crates/harnessport-environments/tests/{identity,local_discovery,wsl_discovery,connector_lifecycle,platform_smoke}.rs` | Fake process/WSL cases и реальные platform smoke только на доступных ОС |
| `crates/harnessport-connector/Cargo.toml`, `src/main.rs` | Лёгкий environment-local `--stdio` процесс; не system service |
| `crates/harnessport-runtimes/Cargo.toml`, `src/{lib,model,docker,podman,discovery}.rs` | RuntimeProvider, Docker/Podman local contexts, sanitized container metadata |
| `crates/harnessport-runtimes/tests/{runtime_discovery,container_sanitize,endpoint_identity}.rs` | Read-only fixtures, no-exec tests и dedup |
| `crates/harnessportd/src/main.rs` | Дополнить существующий CLI `doctor --read-only --json` для ручных evidence runs |
| `fixtures/discovery/{wsl,windows,linux,macos,docker,podman}/` | Санитизированные synthetic command outputs, включая UTF-16 WSL; никаких реальных credentials |

Все новые файлы создаются вместе с тестом владельца функциональности. `EnvironmentDescriptor`, `HostOs`, `EnvironmentKind` и `EnvironmentState` уже заданы R1; R2 их использует, **не переопределяет**. Если понадобится `ConnectorRef`, добавить его в `harnessport-protocol` только с отдельным контрактным тестом.

### Task 1: Environment contract и стабильная идентичность

**Files:** Create `crates/harnessport-environments/Cargo.toml`, `src/{lib,paths}.rs`, `tests/identity.rs`; modify `crates/harnessport-protocol/src/identity.rs` **только при проверенной потребности нового поля**.

**Interfaces:** consume R1 `HostOs`, `EnvironmentKind`, `EnvironmentState`, `EnvironmentDescriptor`; define `DiscoveryScope { permitted_hosts, permitted_roots, include_stopped: bool }`; trait `#[async_trait] EnvironmentProvider::discover(&self, scope: &DiscoveryScope) -> Result<Vec<EnvironmentDescriptor>, PortError>`; `normalize_environment_path(kind: EnvironmentKind, native_path: &str) -> Result<ScopedPath, PortError>` **без** автоматического смешения Win/WSL paths.

- [ ] **Step 1 (red):** `tests/identity.rs`: один native path из Windows и WSL имеет разные scoped identities; две WSL-distros с одинаковым `/home/...` различаются; empty/relative traversal path возвращает typed validation error.
- [ ] **Step 2:** `cargo test -p harnessport-environments --test identity` → FAIL.
- [ ] **Step 3:** реализовать только types/trait/validation, не запускать команды. Новая platform identity не должна изменять R1 SessionRef serialization.
- [ ] **Step 4:** тест → PASS; `cargo test -p harnessport-protocol` → PASS.
- [ ] **Step 5:** commit `feat(env): add scoped environment provider contract`.

### Task 2: Fakeable command runner и native host discovery

**Files:** Create `src/{command,local,windows,linux,macos}.rs`, `tests/local_discovery.rs`, sanitized fixtures.

**Interfaces:** async `CommandRunner::run(&self, executable: &Path, argv: &[OsString], timeout: Duration) -> Result<CommandOutput, PortError>`; `LocalProvider::discover(scope)` returns host descriptor and read-only executable/process candidate metadata. CommandRunner accepts **argv array only**, not `sh -c`, `cmd /c` or user-controlled concatenated shell string.

- [ ] **Step 1 (red):** tests with fake runner: permitted root yields candidate, unapproved root skipped, no command calls beyond explicit allowlist, missing executable → `NOT_INSTALLED`, platform mismatch returns UNSUPPORTED not crash. Verify `stderr`/env values not exported to event payload.
- [ ] **Step 2:** `cargo test -p harnessport-environments --test local_discovery` → FAIL.
- [ ] **Step 3:** implement host-specific probes with bounded timeouts and explicit scopes. Не обойти host permissions и не читать full user home в background.
- [ ] **Step 4:** тест → PASS; `cargo fmt --all -- --check` → exit 0.
- [ ] **Step 5:** commit `feat(env): discover permitted native hosts safely`.

### Task 3 (R2a): WSL discovery без запуска и on-demand connector

**Files:** Create `src/wsl.rs`, `tests/wsl_discovery.rs`, `fixtures/discovery/wsl/*`; modify `src/command.rs` only if needed for UTF-16 output.

**Interfaces:** async `WslProvider::discover(scope: &DiscoveryScope) -> Result<Vec<EnvironmentDescriptor>, PortError>` использует `wsl.exe --list --quiet` и `--list --verbose` только в Windows; async `WslProvider::connect(distro: &EnvironmentId, grant: &Grant) -> Result<ConnectorSession, PortError>` использует `wsl.exe -d <known-distro> --exec <approved-connector-path> --stdio` **только** при отдельном разрешении и проверке пути. Статусы `online|offline|unknown` сопоставляются с protocol `EnvironmentState`, без фиксированного предположения языка сообщений.

- [ ] **Step 1 (red):** tests `stopped_distro_is_listed_without_start`, `utf16_bom_and_crlf`, `localized_status_becomes_unknown`, `distro_name_is_argv_not_shell`, `denied_connect_does_not_spawn`; fake runner asserts no `--exec` during discover.
- [ ] **Step 2:** `cargo test -p harnessport-environments --test wsl_discovery` → FAIL.
- [ ] **Step 3:** implement two-stage list/status parsing, explicit error for WSL unavailable and scoped connect. Не устанавливать Connector в distro и не менять DSH/Pi/OpenCode/Codex без отдельного install consent.
- [ ] **Step 4:** тест → PASS; на реальном Windows после отдельного разрешения проверить `wsl.exe --list --verbose` и read-only inventory, записать stdout **без секретов** и exit code; если нет Windows — `BLOCKED`, не PASS.
- [ ] **Step 5:** commit `feat(env): add consent-based WSL connector discovery`.

### Task 4 (R2a/R2b): Environment-local connector и lifecycle

**Files:** Create `crates/harnessport-connector/Cargo.toml`, `src/main.rs`; `crates/harnessport-environments/tests/connector_lifecycle.rs`; modify R1 plugin host only through stable IPC trait.

**Interfaces:** `harnessport-connector --stdio` talks R1 versioned JSON-RPC with Core; methods `environment.info`, `environment.probe`, `environment.disconnect`; `ConnectorHandle::disconnect()` terminates only HarnessPort-owned helper/IPC, not native agent. Linux/WSL/macOS/Windows binaries use same protocol, no background service required.

- [ ] **Step 1 (red):** `connector_lifecycle.rs`: mock helper handshake, request with wrong env scope → PERMISSION_REQUIRED, disconnect while native fake process exists leaves it alive; connector crash → DISCONNECTED and no auto-restart of native engine.
- [ ] **Step 2:** `cargo test -p harnessport-environments --test connector_lifecycle` → FAIL.
- [ ] **Step 3:** build minimal connector process, no reading user files on startup, no agent installer. `--stdio` transport only, auto-start as system service запрещён.
- [ ] **Step 4:** test → PASS; `cargo build -p harnessport-connector` → exit 0 on current OS.
- [ ] **Step 5:** commit `feat(env): add portable on-demand connector helper`.

### Task 5 (R2c): Local Docker/Podman inventory и sanitized container candidates

**Files:** Create `crates/harnessport-runtimes/Cargo.toml`, `src/{lib,model,docker,podman,discovery}.rs`, `tests/{runtime_discovery,container_sanitize,endpoint_identity}.rs`, synthetic Docker/Podman JSON fixtures.

**Interfaces:** `RuntimeProvider::list_runtimes(scope: &DiscoveryScope) -> Result<Vec<RuntimeRef>, PortError>`; `RuntimeProvider::list_containers(runtime: &RuntimeRef, include_stopped: bool) -> Result<Vec<ContainerCandidate>, PortError>`; `RuntimeRef { host_environment_id, runtime_kind, endpoint_identity }`; `ContainerCandidate { container_id, runtime_ref, state, image, safe_labels, engine_candidates, origin: External, control: Observe }`. `detect_candidate_engines` возвращает `candidate|unverified`, **не** `installed/attached` без Engine Adapter.

- [ ] **Step 1 (red):** tests: Docker `ps -a --format '{{json .}}'`, Podman `ps -a --format json` fixtures; stopped returned; `inspect` Environment variables, credentials and mounts redacted; spy asserts no `exec/start/stop/create/remove`; remote endpoint excluded; одинаковый daemon из Win/WSL dedup only when endpoint identity confirmed; different daemon + same container ID remain distinct.
- [ ] **Step 2:** `cargo test -p harnessport-runtimes --tests` → FAIL.
- [ ] **Step 3:** implement local-only CLI Provider with bounded stdout, JSON parsing, fields allowlist and explicit kind. Не читать raw Docker socket из Engine Adapter, не показывать full `inspect` в UI/events. No runtime installed → typed NOT_INSTALLED.
- [ ] **Step 4:** `cargo test -p harnessport-runtimes --tests` → PASS; `cargo clippy -p harnessport-runtimes --all-targets -- -D warnings` → exit 0.
- [ ] **Step 5:** commit `feat(runtime): discover external Docker and Podman containers`.

### Task 6: Core Environment registry и read-only doctor

**Files:** Modify `crates/harnessport-core/src/{registry,api}.rs`, `crates/harnessportd/src/main.rs`; create `crates/harnessport-environments/tests/platform_smoke.rs`; add `crates/harnessport-core/tests/environment_api.rs`.

**Interfaces:** `EnvironmentRegistry::refresh(scope) -> Result<InventorySnapshot, PortError>` (provider outputs only); `harnessportd doctor --read-only --json --environment <environmentId>` reports host/WSL/runtime/engine **candidates** with status/reason; `GET /v1/environments` returns sanitized list and `GET /v1/runtimes` safe inventory. Read-only doctor explicitly does not `connect`, `exec` or start stopped environments.

- [ ] **Step 1 (red):** tests `discover_does_not_mutate`, `offline_status_not_terminal`, `scoped_environment_not_leaked`, `stopped_container_not_started`, `candidate_engine_not_claimed_live`, `unknown_runtime_is_reported` and CLI JSON output has no env/secrets.
- [ ] **Step 2:** `cargo test -p harnessport-core --test environment_api` и `cargo test -p harnessport-environments --test platform_smoke` → FAIL.
- [ ] **Step 3:** wire providers into Core registry/API, preserve R1 identity/cursors. Для real four engines показывать исполняемые файлы-кандидаты только в выбранной среде; настоящие версии/сессии подтверждаются отдельными Engine Adapters R3–R5.
- [ ] **Step 4:** tests → PASS; `cargo test --workspace` → PASS; `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` → exit 0.
- [ ] **Step 5:** commit `feat(env): expose scoped headless environment inventory`.

### Task 7 (R2b): Platform evidence, fallback и release gate

**Files:** Create `docs/evidence/r2-platform-matrix.md` (только результаты реально выполненных тестов), update R2 documentation; **никаких** product changes без новых failures/tests.

**Interfaces:** Evidence row `{os, architecture, rustc, connector, runtime_kind, command, exit_code, result, limitations}`; statuses `PASS|FAIL|BLOCKED|UNSUPPORTED` для каждого host и runtime. `doctor --read-only` используется только на разрешённых пользовательских стендах.

- [ ] **Step 1:** на Windows x64 (владелец) запустить unit tests, `doctor --read-only`, затем после явного выбора WSL — controlled connector handshake, проверить исходные DSH/Pi/OpenCode/Codex CLI без изменений. Не запускать боевые prompts.
- [ ] **Step 2:** на обычном Linux запустить `cargo test --workspace` и `harnessportd doctor --read-only --json`; зафиксировать версии/runtime и доступность.
- [ ] **Step 3:** на **реальном macOS** (с участием владельца Mac) запустить те же smoke/contract checks, включая отключение Connector. Cross-compile не засчитывается как native PASS.
- [ ] **Step 4:** на доступных Docker/Podman локальных runtimes проверить только `list/inspect-sanitized`, отсутствие `exec/start`; если runtime отсутствует — `NOT_INSTALLED`/`BLOCKED`, **не** подставлять PASS.
- [ ] **Step 5:** записать фактические команды/exit codes и regression summary; независимо перепроверить no-native-change/standalone. Commit `docs(evidence): record R2 platform discovery verification` **только после** наличия реальных данных.

## R2 Gate и handoff к R3–R5

- [ ] Windows/WSL/Linux/macOS env IDs и состояния корректны, нет silent WSL boot и false session merges; на недоступных OS указан BLOCKED.
- [ ] Docker/Podman: provider discovery, running/stopped container candidates, sanitized metadata, no auto-exec и no remote context; **sandbox execution/attach пока не реализовано** (R8a).
- [ ] Реальные four engine installations могут быть только кандидаты до Engine Adapters R3–R5; никаких выдуманных native sessions/live attach.
- [ ] Owner просмотрел evidence и отдельно разрешил переход. Не merge и не запускать native/container agents автоматически.

**Execution method:** выбрать после утверждения планов; этот документ не разрешает фактическую установку/запуск помощника в WSL или на Mac без отдельного согласия владельца стенда.
