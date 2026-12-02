# HarnessPort v2 — архитектурная спецификация

**Статус: ACCEPTED FOR PLANNING (владелец, 2026-11-30).** Документный PR ещё черновой и не объединён; это **не** разрешение начинать код. Исходная база: master @ a154c85. Исполняемая версия остаётся **0.1.0** — документ описывает целевую архитектуру v2, а не уже готовую реализацию.

Ревизия исходников и миграционные решения: [docs/reviews/2026-11-29-v1-audit.md](docs/reviews/2026-11-29-v1-audit.md). Исторические испытания: [docs/verified.md](docs/verified.md).

**Управление проектом:** обязательные правила AI-исполнителей — [AGENTS.md](AGENTS.md); участие разработчиков — [CONTRIBUTING.md](CONTRIBUTING.md); текущая версия/входная точка — [README.md](README.md); принятые и предложенные решения — [docs/adr/README.md](docs/adr/README.md). Наличие roadmap не является разрешением реализации.

## 1. Цель и границы

HarnessPort — независимая платформа обнаружения и управления уже установленными AI coding agents, окружениями, проектами, нативными сессиями и задачами. Движки сохраняют свои установки, конфигурации, учётные данные и собственную историю. HarnessPort не становится обязательным исполнителем и не требует OpenCode в качестве посредника.

**Главный сценарий:** пользователь работает в Pi/DSH/OpenCode/Codex из штатного терминала, приложения **или ранее созданного контейнера**; HarnessPort находит их в разрешённых окружениях, показывает реальные проекты и диалоги, позволяет просматривать, возобновлять и (когда это поддерживается) взаимодействовать с одной живой сессией из нескольких интерфейсов. Существующие контейнеры с агентами предлагается подключить без их пересоздания или изменения.

Цель — полноценная платформа (агенты, окружения, задачи), но реализация поэтапная. **Целевые локальные платформы v2 — Windows, Linux (включая дистрибутивы WSL) и macOS.** Первая проверяемая установка владельца — Windows + WSL; для macOS предусматривается отдельная реальная проверка, в том числе с участием пользователя Mac. **Первый набор Engine Adapters — DSH, Pi, OpenCode, Codex**, но поддержка конкретного движка на конкретной ОС подтверждается отдельно, а не предполагается автоматически. Четыре движка установлены у владельца, однако их версии и API ещё требуется проверить. Claude Code не входит в первый этап. **Локальный контейнерный запуск обязателен для v2:** сначала Docker и Podman (если уже установлены), другие совместимые runtimes — через Provider SDK. Контейнер может изолировать запуск агента и, отдельно, использоваться для развёртывания Core; это разные сценарии. Удалённые серверы реализуются позднее. Внешний вид и настройка фронтенда обсуждаются отдельно; сейчас готовится только API для него.

## 2. Неприкосновенные принципы

1. **No forced install.** Платформа не устанавливает и не обновляет движки без отдельного согласия.
2. **Native source of truth.** Оригинальная история остаётся у агента. Core хранит ссылки и служебные метаданные; импорт-копия не выдаётся за подключение к живой сессии.
3. **Standalone PASS.** Pi, DSH, OpenCode и Codex работают без HarnessPort, после удаления адаптера и при его сбое.
4. **Independent plugins.** Каждый Engine Adapter ставится отдельно. Дополнительный Bridge внутри агента — необязателен, с явным согласием.
5. **Capability negotiation.** Просмотр, возобновление, live attach, отправка, отмена, approvals, модели и инструменты — отдельные возможности; недоступные операции честно маркируются.
6. **Multi-view, safe control.** Много наблюдателей допустимы. Несколько одновременно отправляющих клиентов — только при штатной поддержке; иначе один controller/lease и read-only observers.
7. **Frontend isolation.** UI знает только публичный Core API и нормализованные события, а не внутренние протоколы DSH/Pi/OpenCode/Codex.
8. **Environment identity.** Идентификатор сессии всегда включает среду и установку движка, чтобы одинаковые native ID не смешивались.
9. **Reversible.** Подключение не переписывает нативные файлы сессий, не патчит бинарники и не скрывает ошибки совместимости.
10. **Evidence gates.** Этап считается сделанным лишь с воспроизводимыми проверками и явными ограничениями.
11. **Cross-platform first.** Core и Environment Connector проектируются переносимыми для Windows/Linux/macOS. WSL — Linux-окружение внутри Windows, а не отдельная четвёртая платформа; различаются host OS и environment instance.
12. **Opt-in isolation.** Для нового запуска агент выбирает native или изолированное container environment; если совместимый контейнерный runtime доступен, HarnessPort **предлагает** sandbox, но не запускает его автоматически. Контейнеры не объявляются абсолютной защитой от скомпрометированного агента. Существующие native sessions продолжают работать напрямую и не мигрируют незаметно.
13. **Respect existing containers.** Уже созданные в Docker/Podman контейнеры и их сессии обнаруживаются отдельно; подключение и проверка внутри контейнера — по согласию. Внешние контейнеры никогда не становятся HarnessPort-owned автоматически; завершение подключения не останавливает и не удаляет их.

## 3. Целевая архитектура

~~~text
Future customizable Frontend — отдельный этап
                  |
        Public Core API + Event Stream (versioned)
                  |
  Rust Core (portable): registry, sessions, tasks,
                 approvals, tools, capabilities
                  |
 Environment Connectors: Windows | Linux | macOS
   (WSL = Linux distro + WSL-specific transport)
                  |
  Execution target: native | OCI container
   (Docker/Podman Runtime Provider)
                  |
     Isolated Engine Plugin Host (in environment)
                  |
         DSH | Pi | OpenCode | Codex
                  |
       Native API / optional Live Bridge
~~~

### 3.1 Core / Control Plane

**Утверждённый язык Core — Rust (ADR-0002).** Core владеет реестром окружений и установок, стабильной адресацией проектов/сессий, маршрутизацией запросов, разрешениями, задачами, обработкой событий и восстановлением подписок. **Core — переносимый компонент Windows/Linux/macOS; первая поставка и основное тестирование выполняются на Windows, но размещение Core не зашивается в протокол.** Он не должен находиться внутри WSL для подключения к ней. В будущем локальная установка на macOS/Linux должна использовать те же контракты и работать без Windows. **Core не парсит нативный JSONL/SQLite или wire-протокол конкретного движка** — это ответственность адаптера. Core сохраняет собственный registry, настройки и cursors, но не копирует без нужды полные приватные диалоги. Точный persistent store выбирается на этапе реализации.

### 3.2 Environment Layer

Абстракция вычислительной среды. В целевом v2 поддерживаются локальные хосты 'windows-host', 'linux-host', 'macos-host'; WSL-дистрибутив — экземпляр Linux environment ('wsl-distro') с отдельной идентичностью, discovery и способом запуска из Windows. 'container' — обязательный локальный тип environment для v2 (Docker/Podman Provider); 'remote-host' предусматривается контрактом, но реализуется позже. **Базовые Environment Connectors и Docker/Podman Runtime Providers реализуются на Rust**; сторонние плагины могут использовать другие языки через утверждённый IPC/SDK. Общая логика Connector/Plugin Host должна переиспользоваться между ОС, а платформенные способы обнаружения и IPC — изолироваться.

Обязанности:

- обнаружение только разрешённых локальных окружений, их состояния и stable environmentId;
- определение доступных executables/processes/services, версий и корней конфигурации **без публикации секретов**;
- запуск изолированного plugin-host или подключение к нему; отдельные статусы installed/running/reachable/authenticated;
- environment-aware сопоставление Windows/WSL/Linux/macOS путей, без ошибочного склеивания одинаковых каталогов разных сред;
- восстановление связи, сообщение об offline, scope команд по environmentId.

**Порядок:** сначала проверяем Windows Core + подключаемый по требованию Linux Connector в WSL, затем локальные Core/Connectors на macOS и обычном Linux. macOS и native Linux — обязательные цели v2, не «когда-нибудь после Docker»; их release gate требует выполнения тестов на реальных ОС. Для остановленного WSL выводится offline/last-seen; WSL не запускается без явного действия пользователя, а Connector не требует постоянного фонового сервиса. На Windows начальный WSL transport может запускать Connector через `wsl.exe` и stdio IPC, без привязки к WSL IP; окончательный протокол проверяется в R1/R2. Никакого сканирования LAN/Internet и автоматических изменений native config. Контракт не должен предполагать общую файловую систему или localhost для будущих удалённых узлов.

### 3.3 Engine Layer

Первая четвёрка отдельно устанавливаемых пакетов: 'harnessport-dsh', 'harnessport-pi', 'harnessport-opencode', 'harnessport-codex'. Каждый находит **существующую** установку в выбранной среде, проверяет версию, использует штатные API/SDK/CLI или документированный read-only формат истории, перечисляет проекты и native sessions, сообщает capabilities, по возможности предоставляет live stream и отдаёт собственные ресурсы при отключении.

Engine Adapters остаются язык-независимыми; первый DSH adapter может использовать существующий Node.js-код через процессный IPC. DSH adapter использует уже проверенные SDK stdio bridge и web client v1 как исходную реализацию. Их нельзя удалять до покрытия эквивалентными регрессиями. Другие adapters не должны зависеть от DSH или OpenCode.

### 3.4 Типы подключаемых интеграций

| Тип | Где ставится | Назначение | Обязательность |
|---|---|---|---|
| Engine Adapter | В plugin-host HarnessPort для выбранной среды | Discovery, история, native API | Только для нужного движка |
| Live Bridge | В штатный extension mechanism движка или sidecar | Двусторонний live attach, если штатный API недостаточен | Строго необязателен; согласие отдельно |
| Container Runtime Provider | В Environment Layer, с отдельными разрешениями | Обнаружение Docker/Podman и существующих контейнеров, opt-in attach, отдельно — создание/управление собственным sandbox | Обязательный интерфейс v2; конкретный runtime не устанавливается автоматически |

Bridge не заменяет исполняемые файлы движка и не редактирует его внутренний код/управляемую историю. Установка фиксирует точные изменения, тестирует отключение, поддерживает rollback и fail-open. Без Bridge движок остаётся доступен с меньшими capabilities.

### 3.5 Контейнерный запуск и границы изоляции

**Два независимых сценария:** (A) пользователь запускает сам HarnessPort Core внутри контейнера как вариант развёртывания; (B) Core/Connector запускает конкретную агентскую задачу в отдельном контейнере. **B — основной сценарий безопасности**, A сам по себе не изолирует агентов, запущенных вне этого контейнера. Вариант A не должен требовать монтирования всего пользовательского home или привилегированного доступа к хосту: для работы с нативными агентами нужен отдельный разрешённый Environment Connector.

Локальные Runtime Providers v2: Docker и Podman. Различия API и платформенных реализаций скрыты за versioned provider contract; дополнительные OCI-совместимые контейнерные системы можно подключать позже, не изменяя Engine Adapter. Discovery runtime — read-only; создание image/container, pull и установка внутри него допускаются **только после явного выбора и подтверждения**. Платформа не ставит Docker/Podman и не изменяет host agents автоматически. В sandbox адаптер работает с агентом, доступным **внутри** контейнера; установка на хосте не объявляется автоматически доступной в image. Создаётся отдельная Environment/SessionRef identity, а не фиктивный live attach к исходной native session.

По умолчанию новый sandbox получает непривилегированного пользователя, минимальные capabilities, ограничения CPU/RAM/PIDs, ephemeral writable layer, контролируемые mounts и отсутствие Docker/Podman socket внутри агентского контейнера. Только согласованный workspace разрешается писать; полный `$HOME`, системные директории и хранилища credentials нельзя монтировать по умолчанию. Сетевой egress (включая LLM provider), доступ к secrets, host devices/GPU и запись в рабочее дерево — отдельно выбираемые права. Если runtime не обеспечивает выбранное ограничение, запуск блокируется или явно переходит в менее защищённый профиль **только с подтверждением**, а не имитирует sandbox.

Core и Environment Connector хранят разрешения и журнал решений; управление контейнерным daemon/socket остаётся в доверенном Runtime Provider, не передаётся агенту. Важно: контейнеры разделяют ядро хоста и **не гарантируют полной изоляции** от враждебного кода; для более сильной модели угроз позднее может понадобиться VM-based isolation. Удаление sandbox и очистка его собственных данных не удаляют разрешённые исходные проекты и нативные сессии.

### 3.6 Подключение уже существующих контейнеров с агентами

Runtime Provider сначала **пассивно перечисляет локальные контексты и контейнеры**, включая остановленные: runtime endpoint/ID, container ID, имя, состояние, image, безопасные labels/command hints и доступные подключения. Docker/Podman поддерживают list/inspect; сырые `inspect`-ответы, environment variables, mounts и потенциальные credentials не попадают в события UI или журналы. Если image/labels указывают на DSH/Pi/OpenCode/Codex, контейнер становится лишь **candidate**; достоверное наличие агента требует проверки, а не вывода из имени образа.

HarnessPort предлагает пользователю отдельное действие «Подключить контейнер». Если для настоящего engine/session discovery нужен запуск команды внутри работающего контейнера (`exec`), установка sidecar или доступ к томам, сначала показываются конкретные права и требуется подтверждение. На этапе пассивного сканирования **не выполнять `exec`, не запускать остановленные контейнеры, не менять images, volumes, сеть или config**. При отсутствии безопасного способа проверки отражать `unverified`/`unsupported`, не заявлять ложный live attach.

Существующий контейнер имеет `origin=external` и по умолчанию `control=observe`. После opt-in он получает отдельный EnvironmentRef/EngineInstallation и, при подтверждённых возможностях, реальные SessionRef и native history. Участие HarnessPort не меняет владельца контейнера: отключение означает detach, **не stop/remove/recreate**. Повышение прав до управления внешним контейнером требует отдельного явного соглашения; операции stop/remove запрещены в read-only attach. Только созданный HarnessPort sandbox помечается `origin=harnessport` и может управляться согласно его lifecycle policy.

Идентичность строится по host environment, runtime endpoint/context и container ID: одинаковый daemon, открытый с Windows и WSL, не создаёт две «разные» установки без проверки. Runtime Provider находит контейнер; Engine Adapter определяет агента **внутри конкретного контейнера** и отдельно сообщает возможности чтения истории, resume, watch и send. Внешние контейнеры не требуют установки нового агента или обязательного HarnessPort-bridge.

## 4. Доменная модель

| Сущность | Стабильные поля | Назначение |
|---|---|---|
| Environment | environmentId, type, hostOs, locator, state, capabilities | Windows/Linux/macOS хост, WSL-дистрибутив или локальный контейнер как отдельный environment; удалённый сервер позже |
| EngineInstallation | environmentId, engineId, installationId, executable, version, state | Конкретная копия движка |
| EngineAdapter | adapterId, apiVersion, version, compatibility, permissions | Установленный плагин |
| Project | projectId, environmentId, nativePath, engineRefs | Рабочий проект внутри среды |
| SessionRef | environmentId, installationId, nativeSessionId, projectId, mode, state | Ссылка на нативный диалог, не его копия |
| Task | taskId, environmentId, engineRef, sessionRef?, requestId, executionProfileId?, state, timestamps, outcome | Один запрос на выполнение работы (включая много внутренних шагов), с явным native/sandbox target; не равно Session или Goal |
| ExecutionProfile | profileId, mode, runtimeRef?, imageRef?, mounts, networkPolicy, limits, permissions | Воспроизводимые права и ограничения запуска |
| ContainerInstance | environmentId, runtimeId, runtimeContext, containerId, state, imageRef, origin, controlMode, profileId? | Существующий external/observe или созданный HarnessPort sandbox; отдельная область агентов/сессий |
| Capability | name, supported, reason?, limits? | Возможность конкретного адаптера |
| Event | eventId, streamId, seq/cursor, at, type, subjectRef, payload | Сообщение для всех клиентов |

Нативные пути и ID используются без потери смысла и только в своём environment scope. Один и тот же path из разных ОС или WSL-дистрибутивов требует явного mapper, а не автоматического объединения сессий.

## 5. Plugin SDK v1 — проект интерфейса

### 5.1 Упаковка и разрешения

Целевая форма отдельного манифеста (детали диапазонов версий ещё не утверждены):

~~~json
{
  "id": "harnessport-pi",
  "kind": "engine-adapter",
  "version": "0.1.0",
  "sdkApi": "1",
  "engine": "pi",
  "entry": "adapter.mjs",
  "permissions": ["process.inspect", "session.read"]
}
~~~

Финальная schema должна определять engine compatibility, capabilities, API version, permissions, source/author и version range. Scoped permissions: environment.inspect, process.inspect, session.read, session.watch, session.send, process.start-stop, tool.observe, tool.provide (только при отдельном grant), approval.respond, fs.read:scoped, network:scoped. Расширение прав — только по явному подтверждению.

Runtime Provider имеет отдельный manifest kind и scoped permissions (`container.inspect`, `container.create`, `container.exec`, `container.stop`, `container.remove`) с подтверждением любых изменений. Сторонние адаптеры исполняются отдельно от Core с лимитами, проверенными IPC, таймаутами и типизированными ошибками. Падение одного адаптера не приводит к завершению Core или нативного агента. Механизм подписей/каталога/автоматического обновления — открытое решение, не разрешение на незаметную установку.

### 5.2 Предлагаемые операции

| Операция | Семантика |
|---|---|
| detect(environment) | Найти инсталляции, версии, статус и причины несовместимости |
| getCapabilities(installation) | Сообщить поддерживаемые функции, ограничения и права |
| listProjects(installation) | Перечислить native projects |
| listSessions(project?, cursor?) | Перечислить native sessions с пагинацией |
| getHistory(sessionRef, cursor?) | Прочитать историю без изменения оригинала |
| watchSession(sessionRef, cursor?) | Подписаться на live events или ответить UNSUPPORTED |
| resumeSession(sessionRef) | Возобновить исходную сессию, если поддерживается |
| sendMessage(sessionRef, message, requestId) | Отправить в строго заданную native session с correlation |
| cancel(sessionRef, requestId) | Отменить поддерживаемую операцию, не убивать чужой процесс |
| respondApproval(approvalRef, decision) | Ответить на конкретный ожидающий запрос |
| getModels() / getTools() | Доступные сведения движка, если API поддерживает |
| dispose() | Закрыть только собственные соединения и ресурсы |

Не каждый адаптер обязан реализовать все операции. Унифицированные ошибки: NOT_INSTALLED, NOT_AUTHENTICATED, UNSUPPORTED, INCOMPATIBLE_VERSION, SESSION_NOT_FOUND, BUSY, DISCONNECTED, PERMISSION_REQUIRED, ENGINE_ERROR. Это **проект контракта**, подлежащий proof-of-concept на DSH/Pi; не выпускать его как стабильный SDK раньше контрактных тестов.

Для сторонних разработчиков требуются формальные schemas/TypeScript types, mock adapter, validation, contract-test suite, документация и политика совместимости SDK.

### 5.3 Runtime Provider SDK: существующие контейнеры

- `listRuntimes()` / `listContainers(runtimeRef, includeStopped)` — пассивный каталог локальных endpoints и контейнеров;
- `inspectContainer(ref)` — **санитизированные** метаданные, без передачи переменных среды и секретов;
- `detectCandidateEngines(ref)` — распознавание возможных движков по безопасным признакам с confidence/status, без автоматического `exec`;
- `probeEngines(ref, grantedPermissions)` — отдельно подтверждаемая проверка доступных бинарников/API/сессий в контейнере, когда это возможно без изменения его конфигурации;
- `attachExisting(ref, mode=observe)` / `detach(ref)` — подключение без владения lifecycle;
- `createSandbox(profile, image)` / `stopOwned(ref)` / `removeOwned(ref)` — отдельные mutating capabilities только для созданных/явно управляемых ресурсов.

`external` и `harnessport-owned` ресурсы обязаны иметь разные permissions и lifecycle semantics. `attachExisting` не подразумевает права `stop`/`remove`; `probe` не выполняется без явного разрешения.

## 6. Сессии и одновременное подключение

### 6.1 Discovery → history → attach

1. Environment Layer определяет доступные установки, а Runtime Provider — существующие локальные контейнеры-кандидаты с агентами (включая stopped), не изменяя их.
2. Engine Adapter получает native project/session metadata и capabilities.
3. Core создаёт SessionRef и индексирует метаданные; полная история запрашивается у источника.
4. Frontend позже читает каталог, историю и поток через Core API.
5. Если watch недоступен, показывается read-only history или честно помеченное обновление истории. Если доступен только import/fork, он не называется native live attach.

### 6.2 Live attach / multi-client

Целевое поведение: работающий в терминале Pi или иной агент остаётся живым; HarnessPort одновременно наблюдает прогресс, tool events и approvals, а при штатной поддержке отправляет сообщения в **ту же** сессию. Это **цель**, а не гарантированная возможность всех четырёх движков.

Несколько observers — да; несколько writers — только при подтверждённой engine-level поддержке. В остальных случаях один controller/lease, read-only остальные. Никогда не писать JSONL/SQLite параллельно в обход работающего агента.

Повторное подключение должно восстановить stream/cursor, убрать дубли, не повторно отправить prompt без idempotency подтверждения, различать завершение хода и закрытие транспорта. Pending approvals/questions сохраняются до ответа или подтверждённой отмены.

### 6.3 Модели, инструменты, подтверждения

Модель относится к **конкретному движку/сессии**, а не к не связанному SDK-процессу. Unsupported model switch даёт явную ошибку. Нормализуемые события: message.user, message.assistant.delta/final, thinking, tool.call, tool.result, approval.request/resolved, question.request/resolved, turn.start/end, task.status, session.status, error.

**Утверждённая последовательность:** R1–R5 нормализуют native tool calls/results/approvals и публикуют ToolCatalog/capabilities/grants schemas через Core API для будущего UI. Активное предоставление дополнительных HarnessPort/MCP-инструментов реализуется в R7 как отдельная opt-in capability с permission/security gate, совместимостью по движку и отсутствием скрытого изменения native config. Произвольные native payload допускаются только как диагностическое поле с явным scope, не как обязательная схема UI. Нельзя обходить sandbox/permissions native runtime.

### 6.4 Task, Session и Goal (утверждено)

`Session` — исходный длительный диалог в конкретном движке и окружении. `Task` — один адресованный агенту запрос на выполнение, который может включать много внутренних ходов и вызовов инструментов, иметь собственный `taskId`, `requestId`, lifecycle и outcome. Несколько Task могут относиться к одной Session; новый пользовательский запрос — новая Task. `Goal/Workflow` позднее объединяет несколько Task/Session в оркестрацию. Наблюдение за внешним terminal-run **не** создаёт фиктивной HarnessPort-owned Task без подтверждённой корреляции. Disconnect и retry не равны завершению и не должны дублировать запуск.

## 7. Версионированный Core API для будущего UI

Public API не должен зависеть от UI framework. Ресурсные группы (маршруты/сериализация окончательно определяются при контрактных тестах):

- environments: discover/list/status/connect, включая локальные containers и host OS;
- runtimes/containers/execution-profiles: detect/list/inspect-candidates, request-probe, attach-existing/detach, capabilities, create-owned/stop-owned/status, sandbox policy и ограничения;
- engines: installations/adapters/capabilities;
- projects: list/resolve;
- sessions: list/history/watch/resume/send/cancel;
- tasks: create/list/status/cancel/results (сам scheduler позже);
- models, tools (каталог, capabilities, scoped grants; активное MCP provisioning только на R7), approvals, questions;
- events: stream с cursor/replay/heartbeat и schemaVersion.

Событие должно содержать protocolVersion, eventId, streamId, sequence/cursor, timestamp, environmentId, engineInstallationId, sessionId?, taskId?, type и typed payload. Core обязан передавать точную область действия команды, состояния offline/connecting/ready/working/waiting_approval/disconnected/failed, сведения о tool calls/results, approvals и детальные ошибки.

Будущий UI будет настраиваемым (панели, плотность, темы, рабочие пространства), но **визуальная спецификация отложена**. Сейчас взаимодействие проверяется headless/API клиентом; старый frontend остаётся временным compatibility client. Нативные DSH/Pi/OpenCode/Codex события не просачиваются в публичную API-схему.

## 8. Безопасность

- На первом этапе Core доступен только на loopback. Открытие LAN/Internet и remote transport не включаются автоматически.
- Сканирование только явно разрешённых сред, локальных container runtimes и корней, без произвольного поиска по чужой сети или пользователям. `inspect`-данные контейнеров фильтруются; ни автозапуска остановленных контейнеров, ни автоматического `exec` при пассивном discovery.
- Штатные credentials остаются у движка. Токены, пароли, приватная история не попадают в журнал, UI event stream, PR или telemetry.
- Команды исполняются с отдельными argv, без shell-конкатенации; на запуск, изменение установок, Bridge и расширение привилегий требуется согласие пользователя.
- Подключение и отключение не меняют оригинальные сессии; падение plugin-host не прерывает уже работающий агент.
- Существующие проверки секретов/OCR и local auth v1 сохраняются. Локальный Docker/Podman Provider имеет собственные узкие права и никогда не передаёт daemon socket или privileged mode агенту по умолчанию. Rootless, ограничения ресурсов, mounts, сеть и секреты проверяются фактически (не «по декларации»).
- Для remote сначала отдельная модель identity/authn/authz и защищённого транспорта, **потом** доступ извне.

## 9. Совместимость с v1 и судьба компонентов

SDK stdio и web mux DSH — два транспорта одного будущего DSH adapter. Монолитный server.mjs выделяется в Core/API/adapters только после эквивалентных тестов. Legacy DSH_WSL_*, dsh-wsl profile/cookie и прочие алиасы не удалять без согласованного compatibility window.

Сохраняются frontend/, frontend/plugins/hello, tools/catalog.mjs, profiles/, run.sh, packaging/, тесты, security scans, docs/verified.md и исторические скриншоты. Они могут перейти в legacy/test-only после полноценной замены, но не удаляются этим документом. Подробный KEEP/REFACTOR/DEPRECATE/REMOVE CANDIDATE — в ревизии.

**Никакого разрешения на физическое удаление файлов, замену native credentials, профилей или истории это решение не даёт.** Дефекты v1 (версии/модели, mux lifecycle и др.) исправляются отдельно с reproduction/test. VERSION остаётся 0.1.0 до выпуска исполняемого v2.

## 10. Не входит в первую реализацию

- Дизайн нового frontend и mobile app; заимствование UX OpenChamber/T3/Paseo обсуждать отдельно.
- Автоматическая установка/переустановка/настройка Pi, DSH, OpenCode, Codex.
- Удалённые хосты и контейнеры, SSH/remote, публичный URL, relay, multi-user auth. **Локальные Docker/Podman и containerized execution Core/агентов входят в обязательный scope v2.**
- Полноценный multi-agent scheduler до стабилизации session/adapter contracts.
- Claude Code, платный hosted CI и незапрошенная публикация пакетов.
- Массовая миграция нативных сессий, переписывание их формата, удаление legacy code.

## 11. Контрольные критерии приёмки

1. **Contract:** формальные schema/types для Environment/Engine/Session/Task, capability negotiation, events/error model; сторонний mock adapter проходит тесты без знания DSH.
2. **Discovery:** Windows + WSL обнаруживают четыре установленных у владельца движка, версии/права/статусы; отдельно проверены локальные Core + Connector на реальном macOS и обычном Linux без изменения native files. Не требуется наличие всех четырёх движков на каждой ОС: неизвестные сочетания engine×OS маркируются unverified/unsupported.
3. **History:** проекты и настоящие сессии каждого движка читаются в изолированном тесте; оригинальные файлы не модифицированы, native ID стабильны.
4. **Attach:** для каждого движка документирован verified native live, verified optional Bridge live или честный fallback; нельзя обещать 4/4 live без доказательств.
5. **Standalone:** после отключения адаптера/Bridge четыре исходных CLI работают, активные сессии и конфиги сохранены.
6. **Core API:** headless клиент получает метаданные, историю, нормализованные events, tool calls, approvals, ошибки, reconnect и ограничения.
7. **Compatibility:** существующие v1 регрессии воспроизводимы; новые изменения не удаляют рабочую функциональность, пока её замена не подтверждена.
8. **Container discovery + sandbox:** обнаружены имеющиеся Docker/Podman и их running/stopped containers (отсутствие обработано корректно); контейнеры с агентами предлагаются как candidates, opt-in probe и attach не меняют их состояние, external detach не вызывает stop/remove. Отдельно проверены sandbox новой агентской задачи и контейнерное развёртывание Core, ограниченные mounts/права/сеть/CPU/RAM, изоляция session IDs, безопасное завершение; агент не получает socket/host credentials и standalone host engines не меняются. Гарантии изоляции измеряются тестами.

Каждый gate требует команды, exit code, версии среды и результат; тесты с реальными аккаунтами не должны касаться пользовательских задач без разрешения.

## 12. Открытые решения

1. Фактические версии и native attach API четырёх установленных движков, точные требования к Bridge.
2. Реализация plugin-host/IPC и persistence, политика минимального кэша истории.
3. Формат публичного пакета, проверка подписей и доверие к сторонним авторам.
4. Lease/ownership semantics для одновременной работы terminal + HarnessPort.
5. Лицензия публичного проекта, semver/SDK policy, выбор CI без незапрошенного hosted runner.
6. Детали выполнения локальных Docker/Podman sandbox, политика image trust и UX будущего интерфейса — отдельные решения; удалённые подключения — последующий этап.
7. **Язык Core утверждён:** Rust Core, базовые Environment Connectors и Docker/Podman Providers на Rust; язык-независимые Engine Adapters, см. [ADR-0002](docs/adr/0002-core-language-options.md). **Открыты** точные версии библиотек, упаковка runtime для JavaScript-адаптеров и результат ограниченного proof-of-concept; утверждение языка не разрешает кодовые изменения без R0 и implementation plan.

### 12.1 Согласованные и открытые решения владельца

Независимая проверка документа выделила вопросы, которые меняют не детали кода, а состав ближайшей работы. **Расположение Core, перечень ОС, обязательная локальная контейнерная поддержка, Rust Core с независимыми адаптерами, семантика Task и двухэтапная модель tools/MCP согласованы.** Причины и альтернативы — в [ADR-0001](docs/adr/0001-v2-platform-boundaries.md), [ADR-0002](docs/adr/0002-core-language-options.md) и [ADR-0003](docs/adr/0003-task-and-tools-scope.md).

| Решение | Предлагаемый вариант для первого релиза | Что изменится при ином выборе |
|---|---|---|
| Где запускается Core? | **СОГЛАСОВАНО: portable Core Windows/Linux/macOS, Windows-first deployment.** WSL подключается как Linux-окружение через Connector по требованию; macOS и native Linux — обязательные локальные платформы v2 | Это меняет исходный WSL-first план: требуются portable packaging, платформенный discovery/IPC и реальные macOS/Linux tests; не означает автоматического доступа к Mac по сети |
| Контейнеры? | **СОГЛАСОВАНО: локальный Docker/Podman как вариант развёртывания Core, изолированного запуска агентов и opt-in подключения уже существующих контейнеров с агентами**, с provider abstraction для других runtimes | Container discovery безопасен и пассивен; sandbox требует отдельной policy, images, mounts/secrets/network и измеримых security gates |
| На чём реализовать Core? | **СОГЛАСОВАНО:** Rust Core, базовые Environment/Runtime компоненты на Rust, язык-независимые Engine Adapters; существующий DSH Node transport сохраняется до проверенной миграции (ADR-0002) | Полностью TypeScript и полностью Rust рассматривались, но не выбраны; реализации нужен отдельный R1 plan и ограниченный proof-of-concept |
| Что значит «передавать инструменты» в R7? | **СОГЛАСОВАНО:** R1–R5 — наблюдение, нормализация и Core ToolCatalog/permissions contract; R7 — отдельное opt-in предоставление HarnessPort/MCP tools с явными scoped grants и security gate | Активное предоставление с R1 отвергнуто; неподдерживаемые engine capabilities честно помечаются UNSUPPORTED |
| Что такое Task в первом Backend API? | **СОГЛАСОВАНО:** один запрос на выполнение работы агентом с taskId/sessionRef/requestId и lifecycle; внутри допустимы многие internal steps/tool calls; Session хранит нативный диалог, Goal/Workflow объединяет несколько Task позднее | Одна Task не ограничена одним ответом LLM; внешний terminal-run не выдавать за HarnessPort-owned Task без корреляции |

**Все решения из §12.1 согласованы на уровне архитектуры.** Это не отменяет утверждения SPEC/ROADMAP в R0 и отдельного implementation plan до кода. Остальные технические вопросы §12 остаются открытыми.

## 13. Порядок согласования

Архитектура SPEC V2 принята владельцем **как основа планирования**. Исполнитель сначала читает `AGENTS.md`, эту SPEC, ROADMAP, принятые ADR и соответствующий [план R1](docs/superpowers/plans/2026-11-30-r1-core-contracts.md) или [план R2](docs/superpowers/plans/2026-11-30-r2-environment-connectors.md); затем проверяет конкретный Issue и допуск к фазе. Планы R1/R2 утверждены владельцем 2026-11-30; реализация R1 отдельно разрешена по варианту «один исполнитель» (Issue #2), но в текущей среде блокируется отсутствием Rust toolchain и checkout. Исполнение R2 и merge требуют отдельных решений. Ни merge, ни удаление legacy кода, ни установки Bridge/движков документ автоматически не разрешает.
