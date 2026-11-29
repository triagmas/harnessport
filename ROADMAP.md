# HarnessPort v2 — план разработки

**Статус: PROPOSED, не утверждён к исполнению.** 2026-11-29. Целевая архитектура: [SPEC.md](SPEC.md). Ревизия состояния v0.1.0: [docs/reviews/2026-11-29-v1-audit.md](docs/reviews/2026-11-29-v1-audit.md). Исторический план этапов 0–5 v1 находится в Git history и отдельном архивном документе; их PASS не переносится автоматически на v2.

## 0. Зафиксированное направление

- Платформа класса C: окружения, агенты, задачи, сессии.
- В первую очередь два независимых слоя: **Environment Layer (Windows, Linux, macOS; WSL как Linux-окружение)** и **Engine Layer (DSH, Pi, OpenCode, Codex)**. Core переносим между этими ОС, первоначальный deployment — Windows.
- Отдельные opt-in Engine Adapter плагины и, при необходимости, opt-in Live Bridge. Нативные агенты должны продолжать самостоятельную работу.
- Новый **Frontend — позднее**, после отдельного UX-согласования. Core API, события, tools, approvals и tasks интерфейс уже должны предоставлять.
- macOS и native Linux входят в обязательный локальный scope v2 (проверки на реальных ОС), хотя первый интеграционный стенд — Windows + WSL. Docker/remote — следующие этапы, но без зависимости протоколов от общей файловой системы.
- Публичный SDK для сторонних разработчиков после стабилизации контрактов, не после копирования UI OpenChamber или T3 Code.

## 1. Порядок и приёмка

**Не запускать следующую фазу без результатов предыдущей и согласия владельца.** Задачи разработки оформлять отдельно; здесь не указаны сроки/даты без оценки. Все команды и тестовые данные — безопасны для текущего WSL, без перезапуска рабочих DSH/Pi/OpenCode/Codex.

| Фаза | Цель | Критерий приёмки | Зависит от |
|---|---|---|---|
| R0: Audit/Design | Ревизия v1, SPEC v2, migration inventory | Владелец проверил и утвердил документы; никакого удаления/изменения runtime | — |
| R1: Core contracts | Типы, capabilities, events, ошибки, mock SDK | Независимый mock adapter проходит contract suite и безопасно деградирует при unsupported | R0 |
| R2: Environment discovery | Windows/Linux/macOS Connectors, WSL Linux discovery/transport и plugin-host boundary | Windows + WSL E2E; реальные native Linux/macOS smoke/contract tests до v2 release; чужие файлы не затронуты | R1 |
| R3: DSH adapter | Выделить SDK и web как транспорты одной интеграции | Те же v1 события/сессии, нет смешения моделей, reconnection без дублей; legacy tests проходят | R1–R2 |
| R4: Pi adapter | Обнаружение Pi и native session history | Проекты/диалоги, read-only history, capability-fenced resume/watch, Standalone PASS | R1–R2 |
| R5: OpenCode + Codex | Отдельные адаптеры тех же контрактов | По каждому: detect, list, history; attach/fallback доказан независимо | R1–R2 |
| R6: Live Attach/Bridge | Два интерфейса для одной сессии там, где API позволяет | Live events; без двойной записи; отключение Bridge не ломает CLI | R3–R5 |
| R7: Task/Tools API | Управление platform tasks, tool events и approvals | Headless клиент может маршрутизировать команды и наблюдать результаты, без frontend-specific логики | R1, R3–R6 |
| R8: Docker/Remote | Другие среды и защищённое подключение | Auth, identity, isolation, reconnection, no public exposure by default | R2–R7 |
| R9: New Frontend | Отдельная UX-концепция и настраиваемый UI | Дизайн утверждён, API integration tests и визуальная приёмка | R1–R7; UX согласовывается отдельно |

R3–R5 могут идти независимо после общего контрактного gate и Windows+WSL подэтапа R2, но не должны параллельно менять общий SDK без ревью. Native Linux/macOS валидация R2 обязательна до v2 release, а не блокирует начальную разработку четырёх адаптеров в Windows/WSL. R9 не обязан ждать полноценного remote R8, если local API стабильный.

## 2. Подробности ближайших фаз

### R0 — текущая документационная работа

- [x] Проверить актуальный HEAD, дерево, основные модули и тесты (read-only).
- [x] Зафиксировать архитектурные расхождения и зоны риска в ревизии.
- [ ] Принять SPEC v2, перечень KEEP/REFACTOR/DEPRECATE/REMOVE CANDIDATE.
- [ ] Утвердить последовательность внедрения, не изменяя исполняемый код.
- [ ] После утверждения разработать детальный implementation plan.

### R1 — Core + Plugin SDK contract (без нового UI)

- [ ] Определить типы Environment, EngineInstallation, Project, SessionRef, Task, Capability, Event.
- [ ] Ввести обязательный capability negotiation и error codes.
- [ ] Зафиксировать единый normalized event stream (текст, thinking, tools, approvals, вопросы, статусы, turn).
- [ ] Ввести идентичность окружения/инсталляции/сессии и cursor/reconnect/idempotency semantics.
- [ ] Задать manifest, permissions и IPC plugin-host, совместимые с Windows/Linux/macOS (WSL — Linux variant). Спроектировать uninstall/fail-open.
- [ ] Реализовать mock adapter + contract tests для стороннего SDK; не объявлять SDK stable до DSH/Pi интеграции.

**Gate:** mock adapter выводит каталог сессий, поток событий и демонстрирует unsupported/failure/reconnect; нет доступа к реальным credentials. Точный тестовый инструмент выбирается в implementation plan.

### R2 — Environment Layer (Windows, Linux, macOS; WSL = Linux instance)

- [ ] R2a: создать portable Core с Windows-first deployment и общим Connector contract; найти разрешённые WSL-дистрибутивы и локальные пути движков без установки/перезапуска.
- [ ] R2a: реализовать WSL-specific discovery/launcher (Connector on-demand, без постоянного демона и без автоматического запуска остановленного WSL), Linux plugin-host и безопасный local IPC.
- [ ] R2b: запустить Core/Connector локально на **реальном macOS** (с участием владельца Mac) и **обычном Linux**; проверить сборку, права, пути, discover/stop/reconnect и mock Engine Adapter.
- [ ] Environment-aware path mapping, статусы и scope разрешений для Windows/Linux/macOS/WSL.
- [ ] Создать изолированный plugin-host/transport; отключение не влияет на уже запущенные native процессы.
- [ ] Провести read-only inventory четырёх установок владельца в Windows/WSL и их версий; не предполагать их наличие на Mac/Linux.

**Gate:** среда Windows/WSL различается в API без смешения nativeSessionId; macOS/native Linux проходят локальные smoke/contract tests перед релизом v2; никаких изменений агента. Если Mac недоступен для проверки, статус BLOCKED, а не фиктивный PASS.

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

- [ ] Ресурсы environments/engines/projects/sessions/tasks/models/tools/approvals/questions.
- [ ] Версионирование API, stream replay/cursor, typed errors, permissions.
- [ ] Headless сценарий «выбрать среду → движок → проект → нативную сессию → открыть историю → подписаться → отправить/отменить (если поддержано)».
- [ ] Task lifecycle и журналы; запрет на смешение model/tool/approval с чужой сессией. Предложение (не утверждено): один Task = один явный запуск/ход, multi-turn Goal позже.
- [ ] Нормализованные tool.call/tool.result и approvals для UI; активное предоставление MCP/tools агентам — отдельный permission/security gate, пока не утверждено владельцем.

**Gate:** headless API client проходит весь сценарий; дизайн экранов пока не требуется.

## 3. Сохранение старого кода и сроки удаления

**На этапе документации ничего не удалять.** Сведения по каждому пути — в ревизии.

- KEEP: исходные v1 transports, DSH integrations, tests, security scans, профили, run.sh, packaging, исторические доказательства.
- REFACTOR: daemon/server.mjs → Core/API/adapters; dsh.mjs + web.mjs → harnessport-dsh; env.mjs → Environment; model selection → session-scoped capability.
- DEPRECATE AFTER REPLACEMENT: старый frontend и его магазин, legacy DSH_WSL_* и имена артефактов.
- REMOVE CANDIDATE ONLY BY SEPARATE PR: демо hello из будущей дистрибуции, тестовый upstream proxy после замены тестов, старые aliases/монолит после migration gates.

Условие любого удаления: точный target, поиск usages, тест до/после, обратимость, разрешение владельца. Никакие сессии, credentials, модели и native configs не удалять в ходе рефакторинга.

## 4. Отдельные управленческие задачи

- README, LICENSE и воспроизводимое управление зависимостями нужны до публичной поставки третьим лицам; лицензия — решение владельца.
- GitHub: сейчас master unprotected, нет Issues/PR/Releases/active CI; выбор процесса review/CI сделать отдельно, не подключать платный hosted CI автоматически.
- Версионирование API/SDK должно быть отдельным от номера исполняемого продукта. Пока VERSION = 0.1.0, это не shipped v2.
- UI нужно будет сравнивать с OpenChamber, T3 Code и Paseo; требования к теме, плотности и перестраиваемым панелям оформлять в самостоятельной UX-спецификации после backend contract.

## 5. Правило отчётов

Для каждого этапа фиксировать: scope/не делаем, проверенные версии, тестовую среду, команду, вывод с exit code, что осталось непроверенным, изменения native configs (должны быть нулевые без согласия), ссылки на Issue/PR. Отсутствие тестового доступа или API — статус BLOCKED/UNSUPPORTED, а не PASS.

## 6. Следующее решение владельца

Утвердить или скорректировать SPEC v2 и этот ROADMAP. Расположение Core и Windows/Linux/macOS scope согласованы; открыты scope tool provisioning и минимальная семантика Task (см. SPEC §12.1). После утверждения — технический implementation plan для R1/R2, затем небольшие reviewable PR. Никакого автоматического merge.
