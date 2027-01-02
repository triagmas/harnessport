# HarnessPort v2 — план разработки

**Статус: ACCEPTED FOR PLANNING (владелец, 2026-11-30); документы объединены в `master`.** R1 реализован и объединён 2026-12-02; R2 реализован и объединён в master 2026-12-05 (squash `8599771`); R3 реализован и объединён 2026-12-06 (squash `cb17f12`). Первоначальная версия документа — 2026-11-29. Целевая архитектура: [SPEC.md](SPEC.md). Правила AI-исполнителя: [AGENTS.md](AGENTS.md). Участие разработчиков: [CONTRIBUTING.md](CONTRIBUTING.md). Реестр решений: [docs/adr/README.md](docs/adr/README.md). Ревизия состояния v0.1.0: [docs/reviews/2026-11-29-v1-audit.md](docs/reviews/2026-11-29-v1-audit.md). Исторический план этапов 0–5 v1 находится в Git history и отдельном архивном документе; их PASS не переносится автоматически на v2.

## 0. Зафиксированное направление

- Платформа класса C: окружения, агенты, задачи, сессии.
- В первую очередь два независимых слоя: **Environment Layer (Windows, Linux, macOS; WSL как Linux-окружение)** и **Engine Layer (DSH, Pi, OpenCode, Codex)**. **Утверждённый стек: Rust Core и базовые Environment/Runtime компоненты на Rust, язык-независимые Engine Adapters** (ADR-0002). Core переносим между этими ОС, первоначальный deployment — Windows.
- Отдельные opt-in Engine Adapter плагины и, при необходимости, opt-in Live Bridge. Нативные агенты должны продолжать самостоятельную работу.
- Новый **Frontend — позднее**, после отдельного UX-согласования. Core API, события, tools, approvals и tasks интерфейс уже должны предоставлять.
- macOS и native Linux входят в обязательный локальный scope v2 (проверки на реальных ОС), хотя первый интеграционный стенд — Windows + WSL.
- **Локальные контейнеры обязательны для v2**: Docker и Podman как отдельные Runtime Providers; обнаружение уже созданных контейнеров с агентами и предложение opt-in интеграции, а также native/sandboxed запуск новых задач на выбор и контейнерное развёртывание Core. Другие OCI runtime — через расширяемый контракт. Remote — позже, без предположения общей файловой системы.
- Публичный SDK для сторонних разработчиков после стабилизации контрактов, не после копирования UI OpenChamber или T3 Code.

## 1. Порядок и приёмка

**Не запускать следующую фазу без результатов предыдущей и согласия владельца.** Задачи разработки оформлять отдельно; здесь не указаны сроки/даты без оценки. Все команды и тестовые данные — безопасны для текущего WSL, без перезапуска рабочих DSH/Pi/OpenCode/Codex.

| Фаза | Цель | Критерий приёмки | Зависит от |
|---|---|---|---|
| R0: Audit/Design | Ревизия v1, SPEC v2, migration inventory | Владелец проверил и утвердил документы; никакого удаления/изменения runtime | — |
| R1: Core contracts **DONE (2026-12-02)** | Типы, capabilities, events, ошибки, mock SDK | Независимый mock adapter проходит contract suite и безопасно деградирует при unsupported. Linux/WSL 160 тестов; Windows native 112 переносимых; ACL — R2a; macOS VFS отложен | R0 |
| R2: Environment discovery **DONE (2026-12-05, squash `8599771`)** | Windows/Linux/macOS Connectors, WSL transport, local Docker/Podman + existing container discovery | Linux 228/0; Windows workspace 172/0 + отдельный loopback smoke 1/0 (не дублировать); Windows ACL реализован. Реальные runtime/WSL/engine E2E и macOS — NOT VERIFIED; macOS VFS DEFERRED | R1 |
| R3: DSH adapter **MERGED `cb17f12`** | Выделить SDK и web как транспорты одной интеграции | Те же v1 события/сессии, нет смешения моделей, reconnection без дублей; legacy tests проходят. `adapters/dsh`, bounded watch, scoped idempotency; реальный DSH/web E2E NOT VERIFIED | R1–R2 |
| R4: Pi adapter **MERGED** (`00ebf47`) | Обнаружение Pi и native session history | Read-only history, ветвящаяся история, snapshot watch, bounded JSONL; native prompt/resume NOT VERIFIED | R1–R2 |
| R5: OpenCode + Codex **MERGED** (`ce9b01a`) | Отдельные адаптеры тех же контрактов | Read-only Codex JSONL/ZSTD; OpenCode documented HTTP mock; attach/fallback/native E2E NOT VERIFIED | R1–R2 |
| R6: Live Attach/Bridge **DONE** (observer-only) | Два интерфейса для одной сессии там, где API позволяет | Observer-only OpenCode SSE fixture; controller/Bridge UNSUPPORTED; native live NOT VERIFIED; merge `6b8345b` | R3–R5 |
| R7: Task/Tools API **IMPLEMENTED (merged)** | Управление platform tasks, tool events и approvals | Headless клиент может маршрутизировать команды и наблюдать результаты, без frontend-specific логики | R1, R3–R6 |
| R8a: Local Containers (v2 gate) **MERGED limited fixture/source (PR #22; native runtime BLOCKED / NOT VERIFIED)** | Docker/Podman Providers, attach существующих агентских контейнеров, sandbox новых задач и контейнерный Core | External attach без takeover/stop/remove; sandbox mounts/rights/network/secrets/limits; fixtures/source PASS; native runtime A/B/C и OCI build/run BLOCKED / NOT VERIFIED | R1–R2, R3–R7 |
| R8b: Remote (later) **MERGED limited fixture/source (PR #24; real SSH/runtime BLOCKED / NOT VERIFIED)** | SSH/remote hosts, remote containers, relay | Auth, identity, isolation, reconnection, no public exposure by default; source/hermetic gates accepted, real SSH/remote runtime and Windows/macOS still BLOCKED / NOT VERIFIED | R8a |
| R9: New Frontend **MERGED limited scope (PR #30; Issue #27)** | Отдельная UX-концепция и настраиваемый UI | Дизайн и план утверждены; opt-in `/r9/` за `--r9-ui`, темы/плотность, честные read-only/unsupported/unknown, observer и fixture approvals; Rework #2 (code `33c5f58`) исправил post-dispatch ambiguity/exact `TaskRecord` и bounded logout detach; merged as PR #30 at base `b7a0d2d`, acceptance head `44cbf8904fa5bc591353449f6b697c37593b81e1` (independent Linux HTTP 5/5, Node 167/167, Rust 452 passed / 1 pre-existing R8a EPERM / 0 ignored; fmt/clippy/build passed); **browser/visual acceptance NOT VERIFIED**, native engines/runtime, R8a #18 и v2 release остаются OPEN | R1–R7; UX утверждён отдельно |

R3–R5 могут идти независимо после общего контрактного gate и Windows+WSL подэтапа R2, но не должны параллельно менять общий SDK без ревью. Native Linux/macOS валидация R2 обязательна до v2 release, а не блокирует начальную разработку четырёх адаптеров в Windows/WSL. **R8a обязателен до выпуска v2**, но UI-прототип R9 можно начинать раньше, если Core API стабилен. Remote R8b не является блокером локального UI.

## 2. Подробности ближайших фаз

### R0 — текущая документационная работа

- [x] Проверить актуальный HEAD, дерево, основные модули и тесты (read-only).
- [x] Зафиксировать архитектурные расхождения и зоны риска в ревизии.
- [x] Подготовить в draft PR `README.md`, `AGENTS.md`, `CONTRIBUTING.md` и ADR с явно отмеченными открытыми решениями.
- [x] Принять SPEC v2 и перечень KEEP/REFACTOR/DEPRECATE/REMOVE CANDIDATE как основу разработки (2026-11-30); фактические удаления по-прежнему требуют отдельного разрешения.
- [x] Утвердить последовательность R0–R9 как основу планирования без изменений исполняемого кода (2026-11-30).
- [x] Утвердить ADR-0002: Rust Core + язык-независимые адаптеры; решение архитектурное, код ещё не разрешён.
- [x] Утвердить модель Task в ADR-0003: один запрос/запуск, Session — нативный диалог, Goal/Workflow — будущая композиция.
- [x] Утвердить tools/MCP provisioning в ADR-0003: R1–R5 ToolCatalog/events/permissions, R7 opt-in MCP с отдельным security gate.
- [x] Подготовить отдельные [R1 Core/SDK plan](docs/superpowers/plans/2026-11-30-r1-core-contracts.md) и [R2 Environment plan](docs/superpowers/plans/2026-11-30-r2-environment-connectors.md) в draft PR.
- [x] Владелец 2026-11-30 утвердил планы R1/R2, выбрал одного основного исполнителя и отдельно разрешил R1 по [Issue #2](https://github.com/triagmas/harnessport/issues/2). Исполнение R2 и merge не разрешены.

### R1 — Core + Plugin SDK contract (без нового UI)

**Предусловие:** архитектура R0 принята для планирования; отдельный implementation plan/Issue **должен быть проверен и разрешён владельцем до кода**. ADR-0002 уже утверждает Rust Core; он сам по себе не разрешает создавать Rust workspace, устанавливать зависимости или переписывать работающий Node daemon.

- [ ] Определить типы Environment, EngineInstallation, Project, SessionRef, Task, Capability, Event.
- [ ] Ввести обязательный capability negotiation и error codes.
- [ ] Зафиксировать единый normalized event stream (текст, thinking, tools, approvals, вопросы, статусы, turn), ToolCatalog/capability/grant schemas и typed tool permissions без активной выдачи инструментов на R1.
- [ ] Ввести идентичность окружения/инсталляции/сессии и cursor/reconnect/idempotency semantics.
- [ ] Задать manifest, permissions и IPC plugin-host, совместимые с Windows/Linux/macOS (WSL — Linux variant). Спроектировать uninstall/fail-open.
- [ ] Реализовать mock adapter + contract tests для стороннего SDK; не объявлять SDK stable до DSH/Pi интеграции.

**Gate:** mock adapter выводит каталог сессий, поток событий и демонстрирует unsupported/failure/reconnect; нет доступа к реальным credentials. Точный тестовый инструмент выбирается в implementation plan.

### R2 — Environment Layer (Windows, Linux, macOS; WSL = Linux instance)

- [x] R2a: создать portable Core с Windows-first deployment и общим Connector contract; найти разрешённые WSL-дистрибутивы и локальные пути движков без установки/перезапуска. Core/ACL и discovery реализованы; live WSL connect — NOT VERIFIED.
- [ ] R2a: реализовать WSL-specific discovery/launcher (Connector on-demand, без постоянного демона и без автоматического запуска остановленного WSL), Linux plugin-host и безопасный local IPC.
- [ ] R2b: запустить Core/Connector локально на **реальном macOS** (с участием владельца Mac) и **обычном Linux**; проверить сборку, права, пути, discover/stop/reconnect и mock Engine Adapter.
- [x] R2c: обнаружить установленные Docker/Podman на Windows/Linux/macOS и перечислить существующие running/stopped containers без запуска/установки. Сформировать Runtime Provider contract, identity runtime endpoint + containerId, dedup Windows/WSL при общем daemon и безопасный список engine candidates по image/labels/metadata. Реализовано local-only с spy-тестами; реальные runtime — NOT VERIFIED, daemonless Podman UNSUPPORTED.
- [x] Environment-aware path mapping, статусы и scope разрешений для Windows/Linux/macOS/WSL (ScopedPath, scope, stable identity).
- [x] Создать изолированный plugin-host/transport; отключение не влияет на уже запущенные native процессы (connector lifecycle, kill только своего child).
- [ ] Провести read-only inventory четырёх установок владельца в Windows/WSL и их версий; не предполагать их наличие на Mac/Linux.

**Gate (итог 2026-12-05):** Windows/WSL различаются в API; Loopback HTTP smoke пройден на Linux и Windows; Docker/Podman обнаружение local-only с negative/spy-тестами. **Не подтверждено:** native Linux/macOS smoke, live WSL connect, реальные runtime/container E2E, четыре установки владельца — NOT VERIFIED/BLOCKED, не PASS. macOS VFS DEFERRED; sandbox execution — R8a.

### R3–R5 — четыре adapters

- [ ] DSH: сохранить проверенный SDK JSON-RPC + web mux, выделить в Engine Adapter, нормализовать события, исправить подтверждённые ошибки lifecycle отдельными тестами.
- [ ] Pi: использовать штатные SessionManager/CLI/SDK и реальные native JSONL read-only; проверить ветвление истории и resume.
- [ ] OpenCode: документировать поддерживаемые native APIs, сессии и live semantics без обязательной установки OpenCode заново.
- [ ] Codex: документировать supported app-server/CLI/session APIs и безопасный доступ к native sessions без модификации исходной конфигурации.
- [ ] Для каждого: capability matrix, реальные версии, unsupported/fallback, read-only evidence, Standalone PASS.

**Gate:** четыре обнаруживаемые установки и реальные проекты/сессии, но не заявлять live attach для движка, пока тест не доказал поддержку.

### R6 — Live Attach

- [ ] По каждому движку проверить возможность наблюдения за уже работающей в native CLI сессией.
- [ ] Где требуется — спроектировать отдельно разрешаемый Live Bridge без бинарных патчей.
- [ ] Один controller или документированная engine-native multi-writer модель; остальные — observers.
- [ ] Проверка обрыва, повторного подключения, один promptId, tool events, approvals; после отключения HarnessPort штатная CLI сессия продолжает работать.
- [ ] Проверка безопасного отключения/удаления Bridge.

**Gate:** подтверждённые исходным процессом и HarnessPort события без дублей, независимость native runtime. Если live impossible — обоснованный read-only mode, не фиктивный PASS.

### R7 — Backend API для будущего Frontend

- **Объединено 2026-12-13:** squash `a905810` (код `44ac66e`), приёмка review №6 в реализованном объёме с документированными ограничениями; native live/write/model/cancel/approval/MCP остаются NOT VERIFIED, controller UNSUPPORTED, Bridge NOT_INSTALLED; на момент merge R7 R8/R9 ещё не были начаты (R8a PR #22, R8b PR #24, R9 PR #30 merged позднее). Доказательства — `docs/reviews/2026-12-13-r7-integration-evidence.md`.
- [ ] Ресурсы environments/engines/projects/sessions/tasks/models/tools/approvals/questions, а также runtimes/containers/execution-profiles.
- [ ] Версионирование API, stream replay/cursor, typed errors, permissions.
- [ ] Headless сценарий «выбрать среду → движок → проект → нативную сессию → открыть историю → подписаться → отправить/отменить (если поддержано)».
- [ ] Task lifecycle и журналы; запрет на смешение model/tool/approval с чужой сессией. **Утверждено:** один Task = один пользовательский запрос на выполнение (возможны многие внутренние шаги), Session = нативный диалог, multi-task Goal/Workflow позже. Не создавать фиктивную Task для наблюдаемого native terminal-run.
- [ ] **Утверждено:** реализовать opt-in предоставление дополнительных HarnessPort/MCP-инструментов через совместимые Engine Adapters; необходимы scoped grants, approval flow, аудит и отдельный permission/security gate. Не изменять native config без согласия и не обходить sandbox. Для несовместимых движков — явный UNSUPPORTED.

**Gate:** headless API client проходит весь сценарий; ToolCatalog, native tool events и approvals доступны через Core API, а opt-in MCP provisioning проверен на поддерживаемом движке с тестами прав/отказов/отключения. Не обещать активный MCP для всех четырёх engines без доказательств. Дизайн экранов пока не требуется.

### R8a — Локальный контейнерный запуск (обязательный v2 gate)

- **Follow-up R8a-runtime T2 объединён в master (2026-12-24, squash `2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1`, финальный code SHA `2e5976f854dd5c6e56597141869fe9fd222f21a9`, PR #20 HEAD `62ec64e4b2a8b52eb6745584d6dc8870a6a40213`, финальное ревью №4 ACCEPTED):** ограниченный `runtime_test_mode` для будущих disposable runtime-тестов через shipped API (явно **TEST MODE / NOT CERTIFICATION**; production `allow_real_execution=true` всегда `NOT_VERIFIED`), immutable ownership/digest identity, строгая executor validation, обязательная `runtime_execution_identity` для `requires_runtime=true`, hermetic tests; **post-merge Linux гейты на merge SHA `2e04a62`:** Rust 340/0/0, clippy/fmt rc0, Node 84/84, catalog 8/8; логи сохранены на F:. Windows — **BLOCKED**; реальные Docker/Podman A/B/C **NOT RUN / BLOCKED / NOT VERIFIED**; production certification, daemon-side fencing, cross-process reconciliation и residual TOCTOU остаются вне объёма. **T3 конкретный план подготовлен** (`docs/superpowers/plans/2026-12-24-r8a-t3-docker-runtime.md`), но прогон не начат и требует отдельного согласования; T4–T5, R8b/R9 не начаты. Runtime gate **Issue #18 остаётся OPEN**. Follow-up R8a-runtime T3–T6 объединён в master 2026-12-30 (PR #22, squash `cd2cb332cb8c9bcd0a3e631e702b275a89049e86`, reviewed HEAD `54787627ac196a5a31b0a84e2b788d12cd484083`, код `476f466b6e8273fc870ec290a3d69fbeb0b6856a`) в ограниченном объёме fixture/source: T3 fixture-контракты ownership inspect/reconcile/Task/bounded waits, T4 source-only OCI recipe + compose (isolated base + opt-in host-loopback override), T5 additive routes + shipped-daemon portable fixture (Docker: both-provider inventory, B full lifecycle + restart/reconcile, C attach/probe-plan/detach; Podman: B create/start/inspect + inventory + negative checks; Podman stop/remove и C attach/probe/detach не покрыты; A — source-only recipe), T6 capability matrix/evidence. Post-merge Linux/WSL gates: Rust 360/0/0, clippy/fmt rc0, Node 84/84, catalog 8/8, tracked-tree OCR rc0. Реальные Docker/Podman A/B/C и OCI build/run — **BLOCKED / NOT VERIFIED**; Windows native gates **BLOCKED**; production certification не заявляется; R8a event stream/probe exec не реализованы; Issue #18 OPEN. R8b implementation plan утверждён 2026-12-30 (Issue #23, comment `8210040791`); grouped implementation merged as PR #24 в ограниченном объёме source/fixture (см. ниже). Hermetic gates: Rust 385/0/0, Node 84/84, catalog 8/8; реальные SSH/сеть/remote Docker/Podman/remote adapters — **NOT VERIFIED/BLOCKED**, Windows/macOS **BLOCKED**; R8a Issue #18 OPEN; на тот момент R9 ещё не начат. Документы: `docs/R8B_API.md`, `docs/R8B_REMOTE.md`, `docs/R8B_CAPABILITY_MATRIX.md`, `docs/reviews/2026-12-30-r8b-evidence.md`.
- **Объединено в master (2026-12-15, squash `6da9341`, код `b16842e`, ревью №4) в ограниченном объёме planning/fixture foundation:** провайдеры Docker/Podman (read-only инвентарь + exact plan), external observe/attach без изменения lifecycle, ExecutionProfile и owned sandbox с ownership/recovery, контейнерный recipe Core, API и security gates; fixtures — зелёные (Linux Rust 315/Node 84; Windows Rust 259/Node 81+2 skip). Реальное исполнение заблокировано до сертификации runtime. **Открытый runtime gate (A/B/C, реальные Docker/Podman, task registry, cross-process reconciliation) — ISSUE #18 / NOT VERIFIED/BLOCKED**, не PASS. Доказательства — `docs/reviews/2026-12-13-r8a-evidence.md`.

- [ ] Runtime Provider API: Docker/Podman, capability negotiation, list/inspect existing containers (включая stopped), opt-in probe/attach/detach без владения lifecycle; отдельно — создание/запуск/наблюдение/остановка собственных sandbox environments. Другие runtimes через тот же SDK.
- [ ] Три сценария: (A) упаковка/запуск Core внутри контейнера без опасных host mounts; (B) отдельный sandbox container для новой агентской задачи; (C) подключение уже существующего контейнера с агентом без пересоздания. Не смешивать B/C с live attach native сессии на host.
- [ ] Для C: сначала candidate discovery из image/labels/command, затем только по согласию read-only probe внутри контейнера (если нужен `exec` — отдельное разрешение), Engine Adapter detect/history/capabilities; external container остаётся observer-owned, без stop/remove при detach.
- [ ] Опциональные и явно выбранные images с движками: отсутствие агента внутри sandbox не приводит к автоматической установке host engine или подмене native credentials.
- [ ] Политика ExecutionProfile: минимальные права, non-root/rootless где доступно, контролируемые filesystem mounts, запрет daemon socket/privileged, отдельные network/secrets/GPU grants и ограничения CPU/RAM/PIDs.
- [ ] Тесты отказа: недоступный runtime, запрет host filesystem, отсутствие network rights, неизвестное image, no-write workspace, остановка Core во время задачи, отсутствие leaks и корректное удаление собственного sandbox.
- [ ] Поддерживаемые и фактически проверенные комбинации runtime×OS описать в capability matrix; явные unsupported/blocked вместо обещания изоляции.

**Gate:** Docker и Podman Providers имеют подтверждённые contract tests; на доступных runtime end-to-end проверены (1) список существующих агентских контейнеров и opt-in attach/detach без перезапуска/stop/remove, (2) безопасный запуск и завершение новой задачи в собственном контейнере, (3) отдельное контейнерное развёртывание Core. Контейнерный Engine Adapter подтверждает реальные capabilities/history или сообщает unsupported. Настройки sandbox проверены фактически; обычный контейнер не объявляется непроницаемой границей безопасности. До выпуска v2 обязательны platform checks и обратимость.

### R8b — Remote (позже, без блокировки локальной v2)

- [ ] Защищённое подключение других хостов/remote containers с отдельными identity/authn/authz, без автоматического сканирования сети.
- [ ] Связь и подписки устойчивы к offline/reconnect, без повторного запуска задач.

**MERGED в ограниченном объёме source/fixture (PR #24, 2026-12-31):** squash `35a3529a647f51a14255094de6139376f9818c33`, tree `63d38a1fdc9efd158328b67e2859511a06daf0af`; принят exact head `aeb0f7f3a88d6705b83ba7662bf98dda402342bf`. Реализованы pinned outbound SSH/connector, observe-only remote containers, scoped grants/events/reconnect, durable at-most-once remote dispatch. Принятые результаты: независимый Linux — 431 passed, 1 blocked by R8a Unix-socket EPERM; Node 84/84; fmt/clippy/build passed; вторая переработка — 14 тестов с GREEN-only evidence. Реальные SSH/сеть/remote Docker/Podman/remote adapters, Windows/macOS и actual power-loss durability — **NOT VERIFIED/BLOCKED**. R8b не закрывает обязательный runtime gate R8a (Issue #18 OPEN) и не блокирует локальную v2 UI; на момент merge R8b R9 ещё не был начат (R9 — отдельный PR ниже). Документы: `docs/R8B_API.md`, `docs/R8B_REMOTE.md`, `docs/R8B_CAPABILITY_MATRIX.md`, `docs/reviews/2026-12-30-r8b-evidence.md`. Pre-R9 hardening (Issue #25) **merged as PR #26**, exact `82d56ed97fc2512876d24ab90bdc7c0935cc6e0c` (tree `a68e9032329bdd0b3010a3bf05d1a75902aa6599`), parent `35a3529a647f51a14255094de6139376f9818c33`; final independent fixture/source acceptance at `22d000871a4da89c525a72421ac8ed3c9a304b24` — Rust 447 passed / 1 pre-existing R8a Unix-socket EPERM / 0 ignored, Node 92/92, R7 27/27, dispatch 5/5, gateway 51/51, build/fmt/clippy passed; full workspace non-green only due Issue #18 (OPEN); evidence `docs/reviews/2026-12-31-pre-r9-hardening.md`. R9 merged as PR #30 в ограниченном объёме (acceptance head `44cbf8904fa5bc591353449f6b697c37593b81e1`; browser/visual acceptance NOT VERIFIED): design 31.12.2026 18:25, plan 18:28:57 (Sentinel `7dc0f651ef488191b2b907b9b10635c0`), opt-in `--r9-ui`, evidence `docs/reviews/2026-12-31-r9-frontend.md`.

## 3. Сохранение старого кода и сроки удаления

**На этапе документации ничего не удалять.** Сведения по каждому пути — в ревизии.

- KEEP: исходные v1 transports, DSH integrations, tests, security scans, профили, run.sh, packaging, исторические доказательства.
- REFACTOR: daemon/server.mjs → Core/API/adapters; dsh.mjs + web.mjs → harnessport-dsh; env.mjs → Environment; model selection → session-scoped capability.
- DEPRECATE AFTER REPLACEMENT: старый frontend и его магазин, legacy DSH_WSL_* и имена артефактов.
- REMOVE CANDIDATE ONLY BY SEPARATE PR: демо hello из будущей дистрибуции, тестовый upstream proxy после замены тестов, старые aliases/монолит после migration gates.

Условие любого удаления: точный target, поиск usages, тест до/после, обратимость, разрешение владельца. Никакие сессии, credentials, модели и native configs не удалять в ходе рефакторинга.

## 4. Отдельные управленческие задачи

- README, LICENSE и воспроизводимое управление зависимостями нужны до публичной поставки третьим лицам; лицензия — решение владельца.
- GitHub на дату ревизии v1: master unprotected, не было Issues/PR/Releases/active CI; текущий документационный PR #1 создан в рамках перехода к V2. Выбор процесса review/CI сделать отдельно, не подключать платный hosted CI автоматически.
- Версионирование API/SDK должно быть отдельным от номера исполняемого продукта. Пока VERSION = 0.1.0, это не shipped v2.
- UI нужно будет сравнивать с OpenChamber, T3 Code и Paseo; требования к теме, плотности и перестраиваемым панелям оформлять в самостоятельной UX-спецификации после backend contract.

## 5. Правило отчётов

Для каждого этапа фиксировать: scope/не делаем, проверенные версии, тестовую среду, команду, вывод с exit code, что осталось непроверенным, изменения native configs (должны быть нулевые без согласия), ссылки на Issue/PR. Отсутствие тестового доступа или API — статус BLOCKED/UNSUPPORTED, а не PASS.

## 6. Следующее решение владельца

SPEC V2 и ROADMAP V2 приняты владельцем **для планирования** 2026-11-30 и объединены в `master` (PR #1). Расположение Core, Windows/Linux/macOS scope, обязательные локальные Docker/Podman и Rust Core + язык-независимые Engine Adapters (ADR-0002) согласованы. **Task и двухэтапная модель tools/MCP утверждены** (ADR-0003).

**R1 реализован и объединён 2026-12-02** (PR #3): Linux/WSL — 160 тестов, fmt/clippy 0; Windows native — 112 переносимых тестов, Windows-only fail-closed ok; 49 Unix-only тестов не применимы на Windows. Windows ACL и native Windows readiness — R2a. macOS VFS/TOCTOU остаётся отложенной задачей. Доказательства — `docs/reviews/2026-11-30-r1-evidence.md`.

**R2–R7 реализованы и объединены** (`8599771`, `cb17f12`, `00ebf47`, `ce9b01a`, `6b8345b`, `a905810`); R7 Backend API объединён squash `a905810` (код `44ac66e`) с документированными ограничениями. R4/R5 — read-only adapters, R6 — observer-only live attach, R7 — durable tasks/scoped replay/tools fixture с документированными ограничениями. OpenCode native SSE, DSH/Pi/Codex live, native tasks/tools/MCP и Codex native probe NOT VERIFIED. Legacy aliases — принятое pre-existing DSH compatibility исключение. Windows ACL (R2a) — fail-closed blocker, macOS — NOT VERIFIED. R8a/R8b/R9 merged позднее (PR #22/#24/#30); текущие ограничения — в разделах R8a/R8b/R9 выше.

**R8a-runtime T2 (PR #20) объединён и принят в ограниченном TEST MODE foundation** (squash `2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1`, code SHA `2e5976f854dd5c6e56597141869fe9fd222f21a9`, review #4 ACCEPTED): post-merge Linux гейты Rust 340/0/0, clippy/fmt rc0, Node 84/84, catalog 8/8. Реальные Docker/Podman A/B/C не запускались (NOT VERIFIED/BLOCKED), Windows BLOCKED, production certification не заявляется; T3 plan proposed/awaiting separate approval, T4–T5/R8b/R9 не начаты, Issue #18 OPEN. **R8a-runtime T3–T6 объединён 2026-12-30 (PR #22, squash `cd2cb332cb8c9bcd0a3e631e702b275a89049e86`, reviewed HEAD `54787627ac196a5a31b0a84e2b788d12cd484083`) в ограниченном объёме fixture/source:** post-merge gates на exact merge SHA — Rust 360/0/0, clippy/fmt rc0, Node 84/84, catalog 8/8, tracked-tree OCR rc0; реальные Docker/Podman A/B/C и OCI build/run **BLOCKED / NOT VERIFIED**, Windows **BLOCKED**; production certification не заявляется; R8a event stream/probe exec не реализованы; Issue #18 OPEN. **R8b объединён в master 2026-12-31 (PR #24, squash `35a3529a647f51a14255094de6139376f9818c33`, tree `63d38a1fdc9efd158328b67e2859511a06daf0af`) в ограниченном объёме source/fixture:** принятые Linux результаты — 431 passed, 1 blocked by R8a Unix-socket EPERM; Node 84/84; fmt/clippy/build passed; реальные SSH/сеть/remote runtime, Windows/macOS и actual power-loss durability — **NOT VERIFIED/BLOCKED**; R8a Issue #18 OPEN; R9 на тот момент не был начат. **Pre-R9 hardening merged as PR #26**, exact `82d56ed97fc2512876d24ab90bdc7c0935cc6e0c` (tree `a68e9032329bdd0b3010a3bf05d1a75902aa6599`): canonical history, send correlation, loopback write guards, watcher cleanup и fail-closed state paths; final independent fixture/source acceptance at `22d0008` — Rust 447 passed / 1 pre-existing R8a Unix-socket EPERM / 0 ignored, Node 92/92, R7 27/27, dispatch 5/5, gateway 51/51, build/fmt/clippy passed; Issue #18 OPEN; evidence `docs/reviews/2026-12-31-pre-r9-hardening.md`. **R9** — design approved 31.12.2026 18:25, plan approved 18:28:57 (Sentinel `7dc0f651ef488191b2b907b9b10635c0`); merged as Issue #27 / PR #30 in limited source/fixture scope at base `b7a0d2d` (acceptance head `44cbf8904fa5bc591353449f6b697c37593b81e1`; independent Linux HTTP 5/5, Node 167/167, Rust 452 passed / 1 pre-existing R8a EPERM / 0 ignored; fmt/clippy/build passed): opt-in static `/r9/` behind `--r9-ui`, chat workspace, opaque `SessionRef`, exact-payload task ambiguity fail-close with exact `TaskRecord` first, bounded logout observer detach, auth/observer generations, honest read-only/unsupported/unknown, themed/density and synthetic browser runner; Rework #2 code `33c5f58` (evidence commit follows): local F: R9 Node 75/75 + scanner 1/1 + syntax + synthetic OCR scan; browser and Rust runtime **NOT RUN/BLOCKED** on F: (drvfs suspected/unconfirmed); historical Rework #1 local adapters 90/91 (suspected drvfs, unconfirmed) and Rust fmt/clippy/build rc0; coordinator-reported independent cloud results on Rework #1 code are separately recorded in evidence (Rust 452 passed/1 #18/0 ignored, Node 157/157, archive 321/321 blob SHA, browser NOT RUN); **browser/visual acceptance NOT VERIFIED**, native engines/runtime, R8a #18 и v2 release остаются OPEN; evidence `docs/reviews/2026-12-31-r9-frontend.md`.
