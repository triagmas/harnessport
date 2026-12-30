# HarnessPort

**Независимая платформа для подключения AI coding agents, их окружений, проектов, нативных сессий и задач.**

> **Проект в переходном состоянии.** Исполняемая версия репозитория — `0.1.0`, локальный Node.js gateway/UI для DeepSeek Harness. Архитектура V2 и документы объединены в `master`. R1 (Rust Core / Plugin SDK contracts) реализован и объединён 2026-12-02. R3 (DSH Engine Adapter) реализован и объединён в master 2026-12-06 (squash `cb17f12`); Linux 238 тестов, Windows gates green, реальный DSH/web E2E NOT VERIFIED. R4 (Pi Engine Adapter, read-only) реализован и объединён в master 2026-12-07 (squash `00ebf47`, код `afb7485`): Linux 241 тест; Node 56; Windows Rust 185/Node 54 (2 skip); native prompt/resume и Windows Pi E2E NOT VERIFIED. R5 (OpenCode + Codex, read-only) реализован и объединён в master 2026-12-08 (squash `ce9b01a`, код `ce8c6c7`): Linux Rust 248/Node 75; Windows Rust 192/Node 73 (2 skip); OpenCode native E2E NOT VERIFIED, Codex native NOT VERIFIED; legacy aliases — принятое исключение из-за pre-existing DSH compatibility. R6 (Live Attach/Bridge, observer-only) реализован и объединён в master 2026-12-09 (squash `6b8345b`, код `712bb8c`): Linux Rust 255/Node 83; Windows Rust 199/Node 81 (2 skip); OpenCode native SSE NOT VERIFIED; controller/Bridge UNSUPPORTED/не устанавливался; принятые ограничения — в `docs/reviews/2026-12-08-r6-evidence.md`; legacy aliases — принятое pre-existing DSH compatibility исключение. R8a (Local Container Runtimes) объединён в master 2026-12-15 (squash `6da9341`, код `b16842e`, PR head `7c34975`, ревью №4) в ограниченном объёме planning/fixture foundation: Docker/Podman providers, read-only инвентарь, external observe/attach, ExecutionProfile + owned sandbox lifecycle, containerized Core recipe и backend API; fixtures зелёные — Linux Rust 315/Node 84, Windows Rust 259/Node 81 (2 skip); реальное исполнение заблокировано до сертификации runtime (`allow_real_execution=true` отклоняется, `requires_runtime` → 501), реальные docker/podman не запускались — native E2E NOT VERIFIED/BLOCKED; runtime gate остаётся открытым в Issue #18; R8b/R9 не начаты. Follow-up R8a-runtime T2 (PR #20) объединён в master 2026-12-24 squash `2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1` (финальный code SHA `2e5976f854dd5c6e56597141869fe9fd222f21a9`, PR HEAD `62ec64e4b2a8b52eb6745584d6dc8870a6a40213`, финальное ревью №4 ACCEPTED): добавлен ограниченный `runtime_test_mode` только для будущих disposable runtime-тестов через shipped API (явно TEST MODE, **не production certification**), immutable ownership/digest identity, строгая executor validation и обязательная `runtime_execution_identity`, hermetic tests; production real execution остаётся default-deny (`allow_real_execution=true` → NOT_VERIFIED). Post-merge Linux гейты на merge SHA `2e04a62`: Rust 340/0/0, clippy/fmt rc0, Node 84/84, catalog 8/8. Windows BLOCKED; реальные Docker/Podman A/B/C не запускались — NOT VERIFIED/BLOCKED; T3–T5 не начаты (конкретный план T3 подготовлен и ждёт отдельного согласования); runtime gate Issue #18 остаётся OPEN; R8b/R9 не начаты. Follow-up R8a-runtime T3–T6 подготовлен на ветке `impl/r8a-t3-t6` (не объединён, один PR/консолидированный отчёт в Issue #18): ownership inspect/reconcile, Task terminal gate, bounded timeouts, additive candidate-detail/owned-inspect routes, strict request schemas, scenario A OCI recipe + opt-in host-loopback override, shipped-daemon portable fixture (Docker/Podman, A/B/C, restart/reconcile), capability matrix и evidence; локальные гейты Linux/WSL: Rust 360/0/0, clippy/fmt rc0, Node 84/84, catalog 8/8, OCR rc0. Windows BLOCKED; реальные Docker/Podman A/B/C, OCI build/run и production certification — NOT VERIFIED/BLOCKED (runtime_test_mode — не сертификация); R8a event stream/probe exec не реализованы; Issue #18 остаётся OPEN; R8b/R9 не начаты. R7 (Backend API) реализован и объединён в master 2026-12-13 (squash `a905810`, код `44ac66e`, приёмка review №6): durable Task lifecycle, scoped replay, ToolCatalog/approvals, opt-in fixture MCP и security gate; Linux Rust 286/Node 84, Windows Rust 230/Node 81 (2 skip); native live/write/model/cancel/approval/MCP NOT VERIFIED, controller UNSUPPORTED, Bridge NOT_INSTALLED; R8/R9 не начаты. R2 (Environment Layer) реализован и объединён в master 2026-12-05 (squash `8599771`): Linux 228 тестов; Windows native workspace 172 + отдельный loopback smoke 1 (тот же smoke входит в workspace, отдельно не суммируется). Реальные Docker/Podman/WSL/engine E2E не выполнялись — NOT VERIFIED; macOS VFS отложен. Не путайте заявленные цели с доступными функциями.

## Что работает сейчас (v0.1.0)

- Локальный gateway и веб-интерфейс для DSH, с двумя путями подключения: SDK JSON-RPC через stdio и к существующему `dsh web` через HTTP/WebSocket.
- Локальный loopback-доступ и проверки авторизации; сценарии и результаты исторических тестов описаны в [docs/verified.md](docs/verified.md).
- Вспомогательные профили, скрипты запуска, тесты и инструменты проверки секретов.

**Не реализованы в `master` v0.1.0:** универсальный Windows/Linux/macOS Core, Engine Adapters для Pi/OpenCode/Codex, подключение существующих Docker/Podman контейнеров с агентами, общий Task API и новый настраиваемый интерфейс.

## Видение V2 (проект на рассмотрении)

- Подключаться к **уже установленным** DSH, Pi, OpenCode и Codex без обязательного OpenCode или перенастройки оригинальных движков.
- Обнаруживать их под Windows, Linux, macOS, в WSL и в уже существующих разрешённых контейнерах; показывать реальные проекты и историю сессий.
- По возможности безопасно наблюдать за живой сессией, возобновлять её и отправлять сообщения через подтверждённые engine capabilities. Live Bridge — отдельный opt-in.
- Поддерживать Docker/Podman Runtime Providers, запуск новых задач в изолированных контейнерах и независимую работу нативных агентов.
- Давать версионированный Core API/события будущему настраиваемому интерфейсу. Docker/remote и UI обсуждаются по собственным gates; удалённый доступ не включается автоматически.
- **Утверждённый стек V2:** Rust Core, базовые Environment Connectors и Docker/Podman Runtime Providers на Rust; Engine Adapters — на любом языке через изолированный IPC. Существующий DSH Node transport сохраняется до проверенной замены ([ADR-0002](docs/adr/0002-core-language-options.md)).
- Открыть язык-независимый Plugin SDK для адаптеров, Environment Connectors и Runtime Providers после проверки контрактов.

См. [SPEC V2](SPEC.md), [ROADMAP V2](ROADMAP.md) и [архитектурные решения](docs/adr/README.md). Документы V2 объединены в `master` (PR #1). R1 Core/SDK contracts реализован и объединён (PR #3, 2026-12-02). Изменения V2 нельзя объявлять готовыми без соответствующих PR и тестов.

## Проверка и локальный запуск существующей версии

Проверить номер версии без запуска агентов: `./run.sh --version` (Linux/WSL с Bash).

`./run.sh` предназначен для текущего Linux/WSL-профиля DSH и **не является кроссплатформенным установщиком V2**. Для полноценного запуска требуются установленный Node.js, настроенный DSH web-профиль и токен в файле с правами `0600`, доступный по `DSH_WEB_TOKEN_FILE` или предусмотренному скриптом пути. По умолчанию gateway использует `127.0.0.1:41800`, upstream web — `127.0.0.1:3080`; подробности и проверки — в [run.sh](run.sh) и [docs/verified.md](docs/verified.md).

Не копируйте токены в Issues/PR/чаты. Не открывайте локальный gateway в интернет без отдельного защищённого дизайна. Скрипт запуска может взаимодействовать с текущим DSH-профилем; не выполняйте его на рабочей системе только ради аудита.

У проекта пока нет утверждённой общей лицензии, универсального инсталлятора и воспроизводимого корневого lockfile; это зафиксировано в [ревизии v1](docs/reviews/2026-11-29-v1-audit.md), а не скрыто обещанием «установить одной командой».

## Разработка и участие

- [AGENTS.md](AGENTS.md) — обязательные правила работы AI-исполнителей и порядок чтения документации.
- [CONTRIBUTING.md](CONTRIBUTING.md) — предложения, Issues, PR, тесты и правила разработки плагинов.
- [SPEC.md](SPEC.md) — целевые контракты, ограничения и scope.
- [ROADMAP.md](ROADMAP.md) — последовательность фаз и проверяемые gates.
- [docs/adr/](docs/adr/README.md) — решения и неутверждённые альтернативы.
- [R1 Core/SDK implementation plan](docs/superpowers/plans/2026-11-30-r1-core-contracts.md) и [R2 Environment implementation plan](docs/superpowers/plans/2026-11-30-r2-environment-connectors.md) — планы утверждены владельцем 2026-11-30. R1 реализован и объединён 2026-12-02: Linux/WSL 160 тестов, Windows native 112 переносимых тестов, Windows ACL — R2a, macOS VFS — отложено. Доказательства: [docs/reviews/2026-11-30-r1-evidence.md](docs/reviews/2026-11-30-r1-evidence.md). R2 реализован и объединён 2026-12-05: [docs/reviews/2026-12-02-r2-evidence.md](docs/reviews/2026-12-02-r2-evidence.md); реальные runtime/WSL/engine — NOT VERIFIED.
- **R2 Environment Layer — merged в master** (`impl/r2-environment-layer`, squash `8599771`): scope/identity, local и WSL discovery, connector --stdio, Docker/Podman local-only inventory, Core API и doctor. Windows ACL/state реализованы; macOS, реальные runtime и live WSL E2E — NOT VERIFIED.
- [docs/decisions.md](docs/decisions.md) — исторические решения v1, не глобальный стандарт для V2.

**Принцип:** ни одна идея в SPEC/ROADMAP сама по себе не разрешает разработчику или агенту устанавливать движки, менять native sessions, запускать чужие контейнеры, удалять legacy код либо объединять PR. Это отдельные решения владельца.
