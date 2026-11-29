# HarnessPort v2 — архитектурная спецификация

**Статус: DRAFT / FOR REVIEW.** Дата: 2026-11-29. Исходная база: master @ a154c85. Исполняемая версия остаётся **0.1.0** — документ описывает проект v2, а не уже готовую реализацию.

Ревизия исходников и миграционные решения: [docs/reviews/2026-11-29-v1-audit.md](docs/reviews/2026-11-29-v1-audit.md). Исторические испытания: [docs/verified.md](docs/verified.md).

## 1. Цель и границы

HarnessPort — независимая платформа обнаружения и управления уже установленными AI coding agents, окружениями, проектами, нативными сессиями и задачами. Движки сохраняют свои установки, конфигурации, учётные данные и собственную историю. HarnessPort не становится обязательным исполнителем и не требует OpenCode в качестве посредника.

**Главный сценарий:** пользователь работает в Pi/DSH/OpenCode/Codex из штатного терминала или приложения; HarnessPort находит их в разрешённых окружениях, показывает реальные проекты и диалоги, позволяет просматривать, возобновлять и (когда это поддерживается) взаимодействовать с одной живой сессией из нескольких интерфейсов.

Цель — полноценная платформа (агенты, окружения, задачи), но реализация поэтапная. **Целевые локальные платформы v2 — Windows, Linux (включая дистрибутивы WSL) и macOS.** Первая проверяемая установка владельца — Windows + WSL; для macOS предусматривается отдельная реальная проверка, в том числе с участием пользователя Mac. **Первый набор Engine Adapters — DSH, Pi, OpenCode, Codex**, но поддержка конкретного движка на конкретной ОС подтверждается отдельно, а не предполагается автоматически. Четыре движка установлены у владельца, однако их версии и API ещё требуется проверить. Claude Code не входит в первый этап. Docker и удалённые серверы предусматриваются контрактом, но выполняются позже. Внешний вид и настройка фронтенда обсуждаются отдельно; сейчас готовится только API для него.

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

## 3. Целевая архитектура

~~~text
Future customizable Frontend — отдельный этап
                  |
        Public Core API + Event Stream (versioned)
                  |
  Portable Core: registry, sessions, tasks,
                 approvals, tools, capabilities
                  |
 Environment Connectors: Windows | Linux | macOS
   (WSL = Linux distro + WSL-specific transport)
                  |
     Isolated Engine Plugin Host (in environment)
                  |
         DSH | Pi | OpenCode | Codex
                  |
       Native API / optional Live Bridge
~~~

### 3.1 Core / Control Plane

Core владеет реестром окружений и установок, стабильной адресацией проектов/сессий, маршрутизацией запросов, разрешениями, задачами, обработкой событий и восстановлением подписок. **Core — переносимый компонент Windows/Linux/macOS; первая поставка и основное тестирование выполняются на Windows, но размещение Core не зашивается в протокол.** Он не должен находиться внутри WSL для подключения к ней. В будущем локальная установка на macOS/Linux должна использовать те же контракты и работать без Windows. **Core не парсит нативный JSONL/SQLite или wire-протокол конкретного движка** — это ответственность адаптера. Core сохраняет собственный registry, настройки и cursors, но не копирует без нужды полные приватные диалоги. Точный persistent store выбирается на этапе реализации.

### 3.2 Environment Layer

Абстракция вычислительной среды. В целевом v2 поддерживаются локальные хосты 'windows-host', 'linux-host', 'macos-host'; WSL-дистрибутив — экземпляр Linux environment ('wsl-distro') с отдельной идентичностью, discovery и способом запуска из Windows. 'container' и 'remote-host' предусматриваются контрактом, но реализуются позже. Общая логика Connector/Plugin Host должна переиспользоваться между ОС, а платформенные способы обнаружения и IPC — изолироваться.

Обязанности:

- обнаружение только разрешённых локальных окружений, их состояния и stable environmentId;
- определение доступных executables/processes/services, версий и корней конфигурации **без публикации секретов**;
- запуск изолированного plugin-host или подключение к нему; отдельные статусы installed/running/reachable/authenticated;
- environment-aware сопоставление Windows/WSL/Linux/macOS путей, без ошибочного склеивания одинаковых каталогов разных сред;
- восстановление связи, сообщение об offline, scope команд по environmentId.

**Порядок:** сначала проверяем Windows Core + подключаемый по требованию Linux Connector в WSL, затем локальные Core/Connectors на macOS и обычном Linux. macOS и native Linux — обязательные цели v2, не «когда-нибудь после Docker»; их release gate требует выполнения тестов на реальных ОС. Для остановленного WSL выводится offline/last-seen; WSL не запускается без явного действия пользователя, а Connector не требует постоянного фонового сервиса. На Windows начальный WSL transport может запускать Connector через `wsl.exe` и stdio IPC, без привязки к WSL IP; окончательный протокол проверяется в R1/R2. Никакого сканирования LAN/Internet и автоматических изменений native config. Контракт не должен предполагать общую файловую систему или localhost для будущих удалённых узлов.

### 3.3 Engine Layer

Первая четвёрка отдельно устанавливаемых пакетов: 'harnessport-dsh', 'harnessport-pi', 'harnessport-opencode', 'harnessport-codex'. Каждый находит **существующую** установку в выбранной среде, проверяет версию, использует штатные API/SDK/CLI или документированный read-only формат истории, перечисляет проекты и native sessions, сообщает capabilities, по возможности предоставляет live stream и отдаёт собственные ресурсы при отключении.

DSH adapter использует уже проверенные SDK stdio bridge и web client v1 как исходную реализацию. Их нельзя удалять до покрытия эквивалентными регрессиями. Другие adapters не должны зависеть от DSH или OpenCode.

### 3.4 Два типа плагинов

| Тип | Где ставится | Назначение | Обязательность |
|---|---|---|---|
| Engine Adapter | В plugin-host HarnessPort для выбранной среды | Discovery, история, native API | Только для нужного движка |
| Live Bridge | В штатный extension mechanism движка или sidecar | Двусторонний live attach, если штатный API недостаточен | Строго необязателен; согласие отдельно |

Bridge не заменяет исполняемые файлы движка и не редактирует его внутренний код/управляемую историю. Установка фиксирует точные изменения, тестирует отключение, поддерживает rollback и fail-open. Без Bridge движок остаётся доступен с меньшими capabilities.

## 4. Доменная модель

| Сущность | Стабильные поля | Назначение |
|---|---|---|
| Environment | environmentId, type, hostOs, locator, state, capabilities | Windows/Linux/macOS хост или WSL-дистрибутив как Linux instance; позже контейнер/сервер |
| EngineInstallation | environmentId, engineId, installationId, executable, version, state | Конкретная копия движка |
| EngineAdapter | adapterId, apiVersion, version, compatibility, permissions | Установленный плагин |
| Project | projectId, environmentId, nativePath, engineRefs | Рабочий проект внутри среды |
| SessionRef | environmentId, installationId, nativeSessionId, projectId, mode, state | Ссылка на нативный диалог, не его копия |
| Task | taskId, environmentId, engineRef, sessionRef?, state, timestamps, outcome | Платформенная единица работы |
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

Финальная schema должна определять engine compatibility, capabilities, API version, permissions, source/author и version range. Scoped permissions: environment.inspect, process.inspect, session.read, session.watch, session.send, process.start-stop, tool.observe, approval.respond, fs.read:scoped, network:scoped. Расширение прав — только по явному подтверждению.

Сторонние адаптеры исполняются отдельно от Core с лимитами, проверенными IPC, таймаутами и типизированными ошибками. Падение одного адаптера не приводит к завершению Core или нативного агента. Механизм подписей/каталога/автоматического обновления — открытое решение, не разрешение на незаметную установку.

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

## 6. Сессии и одновременное подключение

### 6.1 Discovery → history → attach

1. Environment Layer определяет доступные установки, не изменяя их.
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

Произвольные native payload допускаются только как диагностическое поле с явным scope, не как обязательная схема UI. Возможность передачи инструментов/MCP агенту — отдельная capability и отдельная проверка прав; не обходить sandbox/permissions native runtime.

## 7. Версионированный Core API для будущего UI

Public API не должен зависеть от UI framework. Ресурсные группы (маршруты/сериализация окончательно определяются при контрактных тестах):

- environments: discover/list/status/connect;
- engines: installations/adapters/capabilities;
- projects: list/resolve;
- sessions: list/history/watch/resume/send/cancel;
- tasks: create/list/status/cancel/results (сам scheduler позже);
- models, tools, approvals, questions;
- events: stream с cursor/replay/heartbeat и schemaVersion.

Событие должно содержать protocolVersion, eventId, streamId, sequence/cursor, timestamp, environmentId, engineInstallationId, sessionId?, taskId?, type и typed payload. Core обязан передавать точную область действия команды, состояния offline/connecting/ready/working/waiting_approval/disconnected/failed, сведения о tool calls/results, approvals и детальные ошибки.

Будущий UI будет настраиваемым (панели, плотность, темы, рабочие пространства), но **визуальная спецификация отложена**. Сейчас взаимодействие проверяется headless/API клиентом; старый frontend остаётся временным compatibility client. Нативные DSH/Pi/OpenCode/Codex события не просачиваются в публичную API-схему.

## 8. Безопасность

- На первом этапе Core доступен только на loopback. Открытие LAN/Internet и remote transport не включаются автоматически.
- Сканирование только явно разрешённых сред и корней, без произвольного поиска по чужой сети или пользователям.
- Штатные credentials остаются у движка. Токены, пароли, приватная история не попадают в журнал, UI event stream, PR или telemetry.
- Команды исполняются с отдельными argv, без shell-конкатенации; на запуск, изменение установок, Bridge и расширение привилегий требуется согласие пользователя.
- Подключение и отключение не меняют оригинальные сессии; падение plugin-host не прерывает уже работающий агент.
- Существующие проверки секретов/OCR и local auth v1 сохраняются. Для Docker/remote сначала отдельная модель identity/authn/authz и защищённого транспорта, **потом** доступ извне.

## 9. Совместимость с v1 и судьба компонентов

SDK stdio и web mux DSH — два транспорта одного будущего DSH adapter. Монолитный server.mjs выделяется в Core/API/adapters только после эквивалентных тестов. Legacy DSH_WSL_*, dsh-wsl profile/cookie и прочие алиасы не удалять без согласованного compatibility window.

Сохраняются frontend/, frontend/plugins/hello, tools/catalog.mjs, profiles/, run.sh, packaging/, тесты, security scans, docs/verified.md и исторические скриншоты. Они могут перейти в legacy/test-only после полноценной замены, но не удаляются этим документом. Подробный KEEP/REFACTOR/DEPRECATE/REMOVE CANDIDATE — в ревизии.

**Никакого разрешения на физическое удаление файлов, замену native credentials, профилей или истории это решение не даёт.** Дефекты v1 (версии/модели, mux lifecycle и др.) исправляются отдельно с reproduction/test. VERSION остаётся 0.1.0 до выпуска исполняемого v2.

## 10. Не входит в первую реализацию

- Дизайн нового frontend и mobile app; заимствование UX OpenChamber/T3/Paseo обсуждать отдельно.
- Автоматическая установка/переустановка/настройка Pi, DSH, OpenCode, Codex.
- Docker, SSH/remote, публичный URL, relay, multi-user auth.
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

Каждый gate требует команды, exit code, версии среды и результат; тесты с реальными аккаунтами не должны касаться пользовательских задач без разрешения.

## 12. Открытые решения

1. Фактические версии и native attach API четырёх установленных движков, точные требования к Bridge.
2. Реализация plugin-host/IPC и persistence, политика минимального кэша истории.
3. Формат публичного пакета, проверка подписей и доверие к сторонним авторам.
4. Lease/ownership semantics для одновременной работы terminal + HarnessPort.
5. Лицензия публичного проекта, semver/SDK policy, выбор CI без незапрошенного hosted runner.
6. Детали Docker/remote и UX будущего интерфейса — отдельные этапы.

### 12.1 Три решения владельца, необходимые до implementation plan

Независимая проверка документа выделила вопросы, которые меняют не детали кода, а состав ближайшей работы. **Расположение Core и перечень ОС согласованы; оставшиеся два варианта — рекомендации, ещё не утверждённые решения.**

| Решение | Предлагаемый вариант для первого релиза | Что изменится при ином выборе |
|---|---|---|
| Где запускается Core? | **СОГЛАСОВАНО: portable Core Windows/Linux/macOS, Windows-first deployment.** WSL подключается как Linux-окружение через Connector по требованию; macOS и native Linux — обязательные локальные платформы v2 | Это меняет исходный WSL-first план: требуются portable packaging, платформенный discovery/IPC и реальные macOS/Linux tests; не означает автоматического доступа к Mac по сети |
| Что значит «передавать инструменты» в R7? | Сначала **наблюдение и нормализация** tool.call/tool.result, approvals и статусов. Контракт capabilities для активного подключения MCP/tools заложить сейчас, реализацию с выдачей прав — отдельным security gate | Активное предоставление инструментов агентам сразу потребует MCP hosting, policy/permissions и изоляцию |
| Что такое Task в первом Backend API? | **Один явный запуск/ход агента** с taskId, sessionRef, requestId, состоянием, логом, result/cancel. Длительные цели, несколько ходов и orchestration — более высокий Goal/Workflow layer позднее | Multi-turn Task с самого начала усложнит persistence, retries и ownership |

До ответа владельца эти варианты нельзя трактовать как утверждённую реализационную базу.

## 13. Порядок согласования

Эта SPEC — дизайн для утверждения владельцем. После согласования составляется implementation plan, затем небольшие PR. Ни merge, ни удаление legacy кода, ни установки Bridge/движков документ автоматически не разрешает.
