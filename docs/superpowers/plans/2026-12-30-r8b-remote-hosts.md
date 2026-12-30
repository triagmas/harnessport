# R8b — Remote hosts and containers: implementation plan (APPROVED)

> **Статус: APPROVED 2026-12-30 (Issue #23, approval comment `8210040791`);
> grouped implementation PR открыт на review, не merged.** Это единый
> implementation plan для Issue #23. Он не является разрешением на merge,
> установку, реальные SSH/сетевые подключения, запуск удалённых контейнеров,
> изменения системных настроек или R9/UI; после реализации и review merge
> требует отдельного решения владельца. R8b не закрывает обязательный
> runtime gate R8a (Issue #18 остаётся OPEN) и не блокирует локальную v2.
>
> База: `master` `cd2cb332cb8c9bcd0a3e631e702b275a89049e86` (PR #22 squash,
> limited fixture/source acceptance). Связанные документы:
> [SPEC.md](../../../SPEC.md), [ROADMAP.md](../../../ROADMAP.md),
> [AGENTS.md](../../../AGENTS.md), ADR-0001/0002/0003. Issue:
> <https://github.com/triagmas/harnessport/issues/23>.

## 1. Цель и границы

Подключить **явно заданные оператором** удалённые хосты по SSH и через них:
читать identity доверенного хоста, получать sanitized inventory удалённых
Docker/Podman контейнеров, делать opt-in observe attach/detach существующих
контейнеров без изменения их lifecycle, а также переиспользовать R7
Adapter/Task/GrantStore/RequestLedger/EventLog для удалённых сессий и запуска
задач. Связь должна переживать offline/reconnect с явными состояниями и
scoped cursor/replay, но **никогда не повторять запуск Task** из-за разрыва,
timeout, restart Core или remote connector.

### 1.1. В scope

- Outbound SSH Core → явно настроенный remote host через системный OpenSSH и
  отдельный operator-owned config; pinned host key; без listener и без
  автоматического discovery сети.
- Новый узкий remote connector (stdio JSON-RPC по SSH), выполняющий только
  allowlisted операции: identity handshake, read-only runtime inventory,
  sanitized container detail, relay к operator-configured Engine Adapters и
  получение/выдачу событий подписок.
- Отдельные remote identity/authn/authz, default-deny grants с expiry и
  scope environment/installation/session/task/container.
- Additive API `/v1/remote-hosts/...` и версионированный протокол `r8b/1`;
  существующие локальные API/события/схемы и standalone движки не меняют
  поведение.
- Durable remote dispatch journal на удалённой стороне и переиспользование
  существующих `request_ledger`, `r7_task_meta`, `event_cursors`.
- Явные состояния offline/reconnect, bounded reconnect/subscriptions, cursor и
  gap handling; hermetic tests с доверенным fake remote peer.

### 1.2. Вне scope (не делать в R8b)

- Публичный listener, ingress, port forwarding, reverse tunnel, relay-сервер,
  multi-user auth, роли/tenancy, публичный URL или автоматическое открытие
  портов.
- Автоматический поиск hosts/SSH-конфигов/ключей, TOFU, сканирование
  LAN/Internet, импорт native credentials, `~/.ssh`, ssh-agent или пароли.
- Удалённое создание/запуск/остановка/удаление/`exec` контейнеров, remote
  owned sandboxes, Task-in-container, remote probe `exec` и remote container
  probe-plan. Remote containers — только `origin=external`,
  `control=observe`.
- Remote MCP server/tool provisioning и R7 tool forwarding; R8b переиспользует
  существующий adapter IPC для session/task/history/attach/watch, но не
  обещает remote MCP. Неподдерживаемая операция возвращает `UNSUPPORTED`.
- R9/UI, live WebSocket/SSE follow для клиентов, новые движки, изменение
  локальных R7/R8a контрактов и схемы Registry.
- Установка remote connector или Engine Adapters на удалённый хост. Бинарь и
  конфиг предоставляет оператор; Core ничего не устанавливает и не копирует.
- Реальные SSH/remote/Docker/Podman проверки: только при отдельном точном
  разрешении владельца; до него — **BLOCKED / NOT VERIFIED**.

## 2. Что уже есть и что переиспользуется

- **Identity/contracts:** `crates/harnessport-protocol/src/identity.rs:83-160`
  (`EnvironmentId`, `EnvironmentKind`, `EnvironmentDescriptor`,
  `SessionRef::identity_key` с length-prefixed env/engine/install/native);
  `errors.rs` (`ErrorCode`, `PortError`); `ipc.rs` (`MAX_FRAME_BYTES=1 MiB`,
  `RequestScope`, JSON-RPC); `schema.rs` и `sdk/schema/v1/`. Локальные
  `EnvironmentKind` — только Host/WslDistro/Container.
- **Environment Layer:** `crates/harnessport-environments/src/lib.rs:30-135`
  (`DiscoveryScope`, `EnvironmentProvider::discover`,
  `stable_environment_id`); `command.rs` (`CommandRunner`, argv-only,
  `env_clear`); `wsl.rs:110-362` (`ConnectorSession` stdio JSON-RPC,
  `ConnectorSpawner`, `ConnectorGrant`). Это локально-специфичный WSL
  транспорт, не SSH.
- **Runtime Providers:** `crates/harnessport-runtimes/src/lib.rs:29-126`
  (`RuntimeKind`, `Origin::External`, `Control::Observe`,
  `ContainerCandidate`, `RuntimeInventory`, `RuntimeProvider::discover`),
  `CliRuntimeProvider` (Docker/Podman, daemon identity, allowlisted labels),
  `validate_local_endpoint` (`609-670`, запрещает `tcp://`/`ssh://` и remote
  Docker context), read-only `ps`/`info`/inspect plans. R8a: `r8a.rs:41-74`
  (`RuntimeGrant`), `541-564` (routes), external attach как observe-запись,
  `r8a-owned.json`.
- **Core API/R7:** `crates/harnessport-core/src/api.rs:44-85` (`CoreState`),
  `704-721` (Router), `757-764` (bearer), `401` (EventLog capacity 1000),
  `1109-1235` (`/v1/events` finite scoped replay + cursor/gap). R7:
  `r7.rs:47-62` (`R7State`/`R7Config`), `269-306` (routes), `998-1292`
  (Task create, durable request key/fingerprint, atomic Task claim),
  `1050-1216` send path через `PluginProcess`; `plugin_process.rs` spawn
  adapter, JSON-RPC framing, timeout/frame limits, policy grants.
- **Idempotency/grants/events:** `core/src/grants.rs:13-26,111-166`
  (`GrantScope` env/install/engine/session/task, `GrantStore`),
  `core/src/events.rs:17-126,170-204` (`EventLog` bounded, dedupe by
  `event_id`, `CursorGap`; in-memory `RequestLedger`), Registry:
  `crates/harnessport-registry/src/lib.rs:17` (`SCHEMA_VERSION=8`),
  `request_ledger` + `claim_send_scoped`/`mark_dispatched_scoped`/
  `release_pending_claim` (`714-875`), `r7_tasks`/`r7_task_meta` (`223-241`),
  `event_cursors` + `save_cursor`/`load_cursor` (`983-1007`). Схема Registry
  **не меняется**.
- **Daemon/connector:** `crates/harnessportd/src/lib.rs` — `R7Config`/
  `R8aConfigFile` (strict `deny_unknown_fields`), startup-only загрузка;
  `main.rs` — `--r7-config`, `--r8a-config`, loopback bind; `http.rs` —
  connector lifecycle. `crates/harnessport-connector/src/main.rs` — только 4
  локальных stdio-метода; это не remote relay.
- **Чего нет:** ни одной реализации SSH/remote/relay/tunnel/listener. R2/R8a
  явно отклоняют `tcp://`, `ssh://` и remote Docker contexts; эта граница
  сохраняется для локальных путей.

## 3. Архитектура R8b

```
loopback client (bearer + R8b grants)
        │
        ▼
Rust Core (127.0.0.1/::1 only)
  ├─ R8b config state + host registry + grant checks + durable state
  ├─ SSH RemoteTransport (outbound, system OpenSSH, argv-only)
  │        │ ssh -F <operator config> ... -- <remote connector> --config <...> --stdio
  │        ▼
  │   harnessport-remote-connector (remote account, no listener)
  │     ├─ identity handshake / allowlisted methods
  │     ├─ CliRuntimeProvider (remote-local Docker/Podman, read-only)
  │     ├─ AdapterHost (same spawn/framing as local adapters)
  │     └─ dispatch journal + bounded event journal (remote state dir)
  ├─ R7 Task/adapters: local ProcessAdapter OR RemoteProcessAdapter
  └─ existing Registry: request_ledger, r7_*, event_cursors (unchanged schema)
```

**Relay — узкий adapter/connector relay, не сетевой туннель.** Core не
открывает порт и не проксирует произвольные соединения. Единственный канал —
outbound SSH stdio к operator-configured connector. Connector не принимает
пути, команды, endpoints или grants от клиента: только от своего server-side
config; Core передаёт лишь allowlisted method + идентификаторы + bounded
params. Никакого общего FS/localhost: remote paths/endpoints непрозрачны и
никогда не подставляются в локальные команды Core.

### 3.1. Выбранные решения и альтернативы

| Вопрос | Выбрано | Отклонённая альтернатива |
|---|---|---|
| Транспорт | Outbound SSH + stdio JSON-RPC к transient connector | Listener/daemon на remote host, reverse relay, public tunnel — публичная поверхность и лишняя инфраструктура |
| Remote identity | Отдельный `host_id` + pinned `known_hosts` fingerprint + `environment_id` + `expected_connector_id`/`host_os`; fail-closed | TOFU, доверие hostname/alias, автоматическое принятие ключа |
| Authn | Взаимная SSH auth (pinned host key + dedicated client key) + handshake binding environment/connector/protocol; no static app secret | Общий пароль/токен в конфиге, импорт `~/.ssh`/agent |
| Authz | Operator-only grants в `--r8b-config` (отдельно от R7 config), default-deny, expiry, scope env/install/session/task/container; remote connector отдельно enforce allowlist | Клиентские grants, доверие remote adapter, один общий grant на всё |
| Runtime boundary | Remote connector сам вызывает локальные read-only Docker/Podman providers; Core получает sanitized DTO; local endpoint validators не ослабляются | Передавать `ssh://`/`tcp://` endpoint в Core `CliRuntimeProvider`; исполнять remote Docker CLI на Core |
| Adapter relay | Тот же versioned adapter IPC, транспорт = SSH/stdin; connector поднимает только allowlisted adapters | Переносить engine parsers в Core; запускать произвольную команду по SSH |
| Task idempotency | Сохранить `request_ledger` + `r7_task_meta`; добавить remote dispatch journal с записью **до** adapter call; API duplicate/restart не пересылают | Автоматический retry после disconnect/timeout; считать `unknown` успехом |
| События | Отдельный R8b stream/cursor/journal; legacy EventEnvelope/EventPayload не менять | Новый enum payload в legacy `/v1/events`; live WebSocket в R9 |
| Persistence | R8b state file рядом с `r8a-owned.json`; Registry schema v8 без изменений | Новая таблица/SCHEMA_VERSION bump, ломающая downgrade |
| Packaging | Новый crate `harnessport-remote-connector` + общий adapter-host; локальный WSL connector не менять | Расширять `harnessport-connector` до remote relay; дублировать spawn/framing в Core и connector |

## 4. Конфигурация и identity

### 4.1. Core-side `--r8b-config` (operator-only, fail-closed)

Файл читается при старте daemon, не доступен клиентам; `deny_unknown_fields`,
регулярный файл, проверка прав (на Unix не group/world-writable; на Windows
использовать существующую ACL-дисциплину, реальная проверка помечается
NOT VERIFIED). Пустой/отсутствующий файл = все R8b операции запрещены, SSH не
запускается. Предлагаемая схема (идентификаторы и значения — пример):

```json
{
  "version": "r8b/1",
  "hosts": [{
    "id": "prod-a",
    "environment_id": "remote-prod-a",
    "host_os": "linux",
    "ssh_program": "/usr/bin/ssh",
    "ssh_config": "/etc/harnessport/ssh/prod-a.conf",
    "known_hosts": "/etc/harnessport/ssh/prod-a.known_hosts",
    "host_key_fingerprint": "SHA256:...",
    "remote_connector": "/opt/harnessport/bin/harnessport-remote-connector",
    "remote_config": "/etc/harnessport/r8b-remote.json",
    "expected_connector_id": "prod-a-connector-1",
    "auto_connect": false,
    "reconnect": { "enabled": true, "max_attempts": 5, "base_ms": 1000, "max_ms": 30000 }
  }],
  "adapter_bindings": [{
    "host_id": "prod-a",
    "adapter_id": "dsh-main",
    "installation_id": "dsh-1",
    "engine_id": "dsh"
  }],
  "grants": [{
    "id": "g-send",
    "permission": "session.send",
    "expires_at_unix_ms": 1760000000000,
    "scope": { "environment_id": "remote-prod-a" }
  }],
  "container_grants": [{
    "id": "g-attach",
    "permission": "container.attach",
    "expires_at_unix_ms": 1760000000000,
    "environment_id": "remote-prod-a",
    "container_id": "0123456789ab",
    "task_id": null
  }]
}
```

Инварианты загрузки:

- `ssh_program`, `ssh_config`, `known_hosts`, remote connector/config paths —
  абсолютные operator-значения; `remote_connector`/`remote_config` проходят
  строгий allowlist символов пути (буквы/цифры/`._/-`, без пробелов,
  метасимволов, NUL, `..`-сегментов), чтобы remote shell OpenSSH не мог
  интерпретировать что-либо вне фиксированной команды.
- `ssh_config`/`known_hosts` — существующие real-файлы; `known_hosts` содержит
  ровно одну pinned запись для host; fingerprint из `host_key_fingerprint`
  обязан с ней совпадать. Проверка выполняется до любого SSH-запуска; нет
  TOFU/fallback на `~/.ssh`, `GlobalKnownHostsFile` или `known_hosts` по
  умолчанию.
- `host.id` уникален; `environment_id` уникален и не пересекается с локальными
  inventory/R7/R8a environments; `EnvironmentId::new` + length-prefixed
  identity не меняются. `host_os` — ожидаемый OS и часть bind identity;
  несовпадение с handshake — `identity_mismatch`.
- `remote_config` — путь, который передаётся remote connector как
  operator-значение; Core его не читает и не принимает от клиента.
- `adapter_bindings` ссылаются на существующий `host_id`; нет manifest path,
  argv, endpoint или environment id от клиента. Remote connector отдельно
  проверяет, что `adapter_id` есть в его allowlist.
- Grants: обычные `Grant` (`core/src/grants.rs`) для `session.read/send/watch/
  attach`, `task.read/cancel`, `remote.host.read`, `remote.connect`,
  `remote.inventory.read`, `remote.events.read`; `container_grants` с
  `expires_at` для `container.inspect`/`container.attach` по точному
  `container_id`/`task_id`. Любой grant без matching scope/срока = deny.
  Клиент не может выдавать/менять grants.
- Загрузка конфигурации только при старте: отзыв = изменение operator-файла +
  restart Core; expiry проверяется на каждом вызове и после `await` повторно
  (generation snapshot). Останов/переподключение также доступны через
  `disconnect`. Новых client-writable admin-роутов для grants нет.
- `auto_connect` по умолчанию `false`: сеть не открывается при старте без
  явного `connect` или `auto_connect=true`. `reconnect` ограничивает попытки;
  при auth/identity/protocol ошибке retry запрещён до исправления конфига.

### 4.2. Remote connector config и identity

Remote connector запускается как transient stdio-процесс (`--stdio`) через SSH;
он не daemon, не слушает порт и читает свой server-side config по пути из
`remote_config`. Схема (strict `deny_unknown_fields`): `version: "r8b/1"`,
`environment_id`, `connector_id`, `host_os`, `state_dir` (dedicated 0700),
`adapters` (`id`, `engine_id`, absolute `manifest`), `runtimes` (optional
operator-заданные абсолютные executable и remote-local endpoints; иначе
remote-local default PATH), `limits` (bounded). Remote connector проверяет файл
и права, не показывает его клиентам, не логирует содержимое/ключи.

**Handshake (`initialize`)**:

1. Core запускает OpenSSH с pinned config/known_hosts и фиксированной командой
   `<remote_connector> --config <remote_config> --stdio`.
2. Первый JSON-RPC вызов — `initialize` с `protocol_version:"r8b/1"` и
   случайным nonce/идентификатором попытки (не секрет, не сохраняется в
   логах). Connector отвечает `environment_id`, `connector_id`, `host_os`,
   `protocol_version`, `capabilities`, `journal_epoch`.
3. Core сравнивает ответ с **своим** конфигом: environment_id, connector_id,
   host_os, версия протокола. Любое несовпадение/неизвестная major версия
   закрывает SSH-процесс, пишет типизированный `IDENTITY_MISMATCH`/
   `INCOMPATIBLE_VERSION`, не выполняет runtime/adapter вызовы и не меняет
   state. Handshake — привязка приложения к уже аутентифицированному SSH peer,
   а не замена SSH host-key проверки.

**SSH argv/env invariants** (`SshRemoteTransport`, новый код): argv-only без
shell; `Command` с `env_clear` (минимальный allowlist, достаточный OpenSSH,
без `SSH_AUTH_SOCK`/native credentials по умолчанию); `-F <ssh_config>`;
`-T`; фиксированный host alias из конфига; опции, перекрывающие небезопасные
значения config: `BatchMode=yes`, `StrictHostKeyChecking=yes`,
`UpdateHostKeys=no`, `UserKnownHostsFile=<known_hosts>`,
`GlobalKnownHostsFile=<null-device>`, `IdentitiesOnly=yes`,
`IdentityAgent=none`, `PasswordAuthentication=no`,
`KbdInteractiveAuthentication=no`, `PubkeyAuthentication=yes`,
`ForwardAgent=no`, `ForwardX11=no`, `ClearAllForwardings=yes`,
`ProxyJump=none`, `ProxyCommand=none`, `PermitLocalCommand=no`,
`RequestTTY=no`, `CanonicalizeHostname=no`. Никаких `-L/-R/-D`,
`ProxyCommand`, `RemoteCommand` или произвольных аргументов из API.
`ssh_program` вызывается по абсолютному пути; не использовать недоверенный
PATH. Timeout подключения bounded (`connect_timeout`, default 10s), процесс
убивается при shutdown/ошибке.

## 5. Remote connector protocol (`r8b/1`)

Bounded JSON-RPC 2.0 line protocol поверх stdin/stdout, максимум кадра 1 MiB
(reuse `MAX_FRAME_BYTES`), таймауты на вызов, обязательный `initialize` до
любых методов; stdout — только protocol frames, stderr — sanitized diagnostics
(не пробрасывается клиентам и не содержит prompt/ключей). Любая ошибка
валидации закрывает соединение/возвращает типизированный `PortError`.

| Method | Назначение / ограничения |
|---|---|
| `initialize` | Единожды; handshake identity/capabilities/epoch; без секретов |
| `environment.info` | Read-only host metadata/supported features |
| `runtime.inventory` | Read-only sanitized `RuntimeInventory` через remote-local `CliRuntimeProvider` (`ps/info`); raw inspect/env/mount не выходит |
| `container.inspect` | Sanitized detail по точному `runtime`+`container_id` из свежего inventory; без raw inspect, без endpoint-команд |
| `adapter.open` | Открыть allowlisted adapter по `adapter_id`; manifest spawn как у локального adapter-host (argv, env_clear, cwd) |
| `adapter.rpc` | Allowlisted adapter methods детерминированные R7 (detect/listSessions/getHistory/attach/poll/detach/watch) с bounded frames/timeout; connector не исполняет engine-specific логику |
| `adapter.dispatch` | Атомарная запись dispatch journal → один `sendMessage` в adapter → результат; duplicate dispatch_id не исполняется повторно |
| `adapter.dispatch_status` | Read-only статус dispatch по `dispatch_id`; отсутствие записи не доказывает неисполнение |
| `adapter.close` | Завершить adapter child, очистить handle |
| `events.subscribe`/`events.poll`/`events.unsubscribe` | Scoped cursor replay из bounded journal connector; `epoch`/`CursorGap`; без prompt/history/секретов |

**Allowlist:** connector принимает только методы таблицы и только
зарегистрированные adapters/runtimes; никаких shell/exec/file/port/RPC
passthrough. `adapter.rpc` reject unknown method и path/argv params; adapter
manifest уже проверен и закреплён в remote config. `adapter.open`/`rpc`/`dispatch`
содержат только идентификаторы и bounded params; `params` adapter IPC
валидируются существующим контрактом `harnessport-protocol`/`ipc.rs`.
Connector не возвращает raw stderr, env, mounts, inspect JSON или private
history; ошибки нормализуются в `{code, message}` с санитизацией.

**Events:** connector держит bounded журнал на `stream` (`host`, `runtime`,
`adapter:<id>`), monotonic cursor и `journal_epoch`. События — только
нормализованные R8b DTO: `runtime_inventory_changed` (без сырых данных),
`adapter_event` (relayed adapter notification/event в существующем versioned
контракте, scope проверяется Core), `gap`/`resync_required`. Полный текст
prompt/истории/секретов в журнал не пишется. Журнал durable-восстанавливается
из remote state dir; при потере/повреждении epoch меняется → Core считает
cursor недействительным и делает resync, не продолжая «с дырой».

## 6. Authz и grants

Оператор задаёт grants только в `--r8b-config` (Core) и allowlist в remote
config. Проверка выполняется **до** любого remote RPC и повторно после
`await`/перед мутацией state; несовпадение generation → отказ, без утечки
событий/частичного Task.

| Операция | Permission | Scope |
|---|---|---|
| Список/статус host, events | `remote.host.read` (+ `remote.events.read` для events) | environment_id |
| Connect/disconnect | `remote.connect` | environment_id |
| Remote runtimes/containers list, refresh | `remote.inventory.read` | environment_id |
| Container detail | `container.inspect` | environment_id + exact container_id (+ optional task_id) |
| Container observe attach/detach | `container.attach` | environment_id + exact container_id (+ optional task_id) |
| Remote engine detect/list sessions/history/attach/watch | существующие R7 `session.read`/`session.watch`/`session.attach`/`task.read` и т.д. | environment_id + installation_id/engine_id/session_ref/task_id |
| Remote Task send | `session.send` (существующий permission) + R7 policy | env/installation/session/task |
| Remote Task read/cancel | `task.read`/`task.cancel` | env/installation/task |

- Default-deny: пустой конфиг/нет grant/истёк срок/чужой environment/
  несовпадающий installation/engine/session/task/container → `PERMISSION_REQUIRED`
  до вызова remote peer. Cross-environment запрос не может использовать grant
  соседней среды.
- Remote connector дополнительно enforce-ит собственный allowlist adapters/
  runtimes; он не получает grants Core и не может «разрешить» операцию,
  отклонённую Core.
- Revocation: expiry проверяется по часам; отзыв = operator config +
  restart Core; активные remote sessions/attachments при смене конфига
  закрываются/инвалидируются, grants со старой generation не действуют.
  Remote peer не может изменить Core grants.
- Секреты: private keys/passphrases/agent/native credentials не читаются и не
  логируются; не выводятся в API/events/errors/argv. SSH-ошибки и stderr
  санитизируются; canary-тесты проверяют отсутствие секретов во всех
  артефактах.

## 7. Remote Runtime и containers

- Core-side `RemoteRuntimeProvider`/controller вызывает `runtime.inventory` и
  `container.inspect` через remote transport; локальный `CliRuntimeProvider`,
  `validate_local_endpoint`, `OperatorExecutor`/`CertifiedRuntimeExecutor` не
  получают remote endpoints. `tcp://`/`ssh://`/remote Docker contexts остаются
  запрещены для локального пути.
- Remote inventory хранится отдельно от локального `InventorySnapshot` в
  R8b state/cache и не подмешивается в `/v1/runtimes`; наружу отдаются
  sanitized DTO из `RuntimeInventory`/`ContainerCandidate` (allowlisted labels,
  `origin=external`, `control=observe`). Endpoint/daemon id используются только
  как непрозрачная identity внутри R8b; Core не передаёт их локальным
  executor/CLI и не выводит секреты.
- Контейнер адресуется `(host_id, environment_id, runtime, container_id)`.
  Ключи attachments/кэша включают host/environment (не повторяем известную
  коллизию container id между средами); точный id обязателен, имя не
  identity. Свежесть: attach/detail требуют наличие кандидата в актуальном
  remote inventory; после reconnect inventory перезагружается.
- Attach — opt-in observe запись Core (как R8a external attach): сохраняется в
  `r8b-state.json` с `lifecycle_untouched: true`; detach удаляет только
  observation-запись, **не** вызывает remote Docker/Podman stop/remove/exec.
  Никаких маршрутов create/start/stop/remove/exec/owned sandbox/probe exec для
  remote containers нет; неподдерживаемые операции → `UNSUPPORTED`/
  `NOT_IMPLEMENTED`.
- Remote Docker/Podman discovery выполняется remote connector-ом только
  read-only (`ps`/`info`/sanitized inspect) в его локальном контексте; никаких
  remote CLI endpoints из Core, вложенного SSH/`DOCKER_HOST=ssh://` или
  автоматического запуска daemon/runtime. Если runtime отсутствует/недоступен
  на remote host — `NOT_INSTALLED`/`BLOCKED`, без установки.
- Real container inventory/attach остаётся **NOT VERIFIED** до реального
  remote smoke (см. §12); hermetic tests проверяют только контракт и
  отсутствие мутаций.

## 8. Remote Engine Adapters, R7 Task и отсутствие повторного запуска

### 8.1. Adapter relay

- Из `core/src/plugin_process.rs` выносится низкоуровневый adapter host
  (spawn/argv/env_clear/manifest validation/stdio framing/timeout/kill) в
  переиспользуемый крейт `harnessport-adapter-host`; `ProcessAdapter` в Core
  сохраняет grants/ledger/attach semantics и использует этот crate. Remote
  connector использует тот же crate со своим allowlist-конфигом, не дублируя
  spawn/протокол и не перенося engine parsers в Core.
- Core получает `RemoteProcessAdapter` (реализует существующий `PluginPort`/
  adapter methods) через remote transport; engine-specific логика остаётся в
  Engine Adapter на remote хосте. Локальный код адаптеров и DSH Node transport
  не меняются.
- Remote sessions/tasks доступны через существующие R7 операции для remote
  `SessionRef`: discovery (`/v1/remote-hosts/{id}/engines`), history, attach/
  poll/detach, `POST /v1/tasks`, `GET /v1/tasks`, task get/cancel. Локальные
  `/v1/engines`, `/v1/environments`, `/v1/runtimes`, `/v1/sessions` сохраняют
  локальный смысл; remote-aware клиент получает remote discovery через новый
  R8b route. Все refs валидируются по binding/env/installation/engine, как в
  R7 `create_task`; forged/чужие `SessionRef` → `SESSION_NOT_FOUND`/отказ до
  отправки.
- Remote MCP provisioning/tool calls не входят в R8b; соответствующие запросы
  для remote среды получают `UNSUPPORTED` (локальный R7 функционал не
  затронут).

### 8.2. Durable dispatch journal и at-most-once

Существующие инварианты R7 сохраняются: `r7_task_meta.request_key` +
fingerprint защищают duplicate Task POST; `request_ledger` (`pending`→
`dispatched`, owner token/lease) защищает send path; `create_task` создаёт
Task и отправляет ровно один раз; `recover_r7_tasks_impl` при рестарте Core
помечает незавершённые Task `disconnected`, а не перезапускает их. R8b
добавляет удалённую сторону:

1. Core формирует детерминированный `dispatch_id` из Task/request scope и
   payload fingerprint (без секретов), сохраняет метаданные Task ↔ remote
   dispatch (включая `dispatch_id`, host, state) в `r8b-state.json`; это не
   заменяет и не дублирует существующие Registry-таблицы `r7_tasks`/
   `r7_task_meta`/`request_ledger`.
2. Перед adapter call Core проходит существующий durable claim/mark-dispatched
   и отправляет `adapter.dispatch` с `dispatch_id`, scope и fingerprint.
3. Connector **сначала** атомарно пишет запись `dispatching` в durable
   journal (`remote state dir`, 0600, temp+rename+fsync), затем одним вызовом
   `sendMessage` в adapter; после ответа обновляет запись терминальным
   статусом/metadata. Повторный `adapter.dispatch` с тем же `dispatch_id`:
   если payload fingerprint совпадает — возвращает сохранённый статус **без
   повторного вызова**; при другом fingerprint — `CONFLICT` без вызова.
   Journal не хранит prompt/history/секреты — только dispatch identity,
   fingerprint, state, timestamps и bounded non-content metadata.
4. Разрыв/timeout/остановка на любой фазе:
   - Core не считает результат успехом; Task остаётся `unknown`/`disconnected`
     (существующая семантика R7); повтор с тем же `request_id` возвращает
     deduplicated/outcome_unknown и **не** вызывает adapter второй раз.
   - После reconnect Core делает bounded read-only `adapter.dispatch_status`
     для незавершённых remote dispatches. Запись `dispatching`/отсутствие
     записи не даёт права на повтор; отсутствие записи не трактуется как
     «не доставлено». Терминальный статус из journal может обновить
     наблюдаемый Task без повторной отправки; при сомнении Task остаётся
     `unknown`/`disconnected`.
   - Core restart не пересылает Task: durable ledger/Task остаётся
     dispatched/unknown; remote journal сохраняет audit; новый запрос возможен
     только с новым `request_id` по явному решению пользователя.
   - Connector restart: journal переживает restart; duplicate `dispatch_id`
     не исполняется; при повреждении/потере journal отсутствие записи всё
     равно не разрешает auto-retry.
5. Гарантия: не более одного adapter `sendMessage` на `dispatch_id` при
   любом сочетании disconnect/timeout/duplicate API/Core restart/connector
   restart. Цена — возможный `unknown` без результата; это документируется и
   не маскируется под success.

## 9. Reconnect, состояния и подписки

### 9.1. Явные состояния host

`RemoteHostState`: `configured`, `connecting`, `authenticating`, `online`,
`reconnecting`, `offline`, `identity_mismatch`, `auth_failed`, `incompatible`,
`failed`. Статус содержит `host_id`, `environment_id`, `state`, optional
`last_seen_at`/`connected_since`/`attempt`/`next_retry_at` и типизированный
`last_error {code, message}` без секретов/путей. Legacy
`EnvironmentState` не расширяется: `/v1/environments` остаётся локальным;
remote-aware клиент использует `/v1/remote-hosts`.

- `connect` (или `auto_connect=true` при старте) → `connecting` →
  `authenticating` → `online`; ошибка spawn/SSH auth/identity/protocol даёт
  соответствующее состояние и **не** retry для identity/auth/incompatible.
- Потеря активной online-сессии → `reconnecting` с bounded exponential
  backoff (`base_ms`→`max_ms`), не более `max_attempts`, затем `offline`.
  `disconnect` → `offline` немедленно, без retry. Повторный `connect` —
  явный.
- Во время reconnect: in-flight RPCs завершаются `DISCONNECTED`/`TIMEOUT` без
  auto-resend; attachments помечаются `interrupted`/освобождаются; новые
  Task/attach требуют `online` и свежего discovery.
- `auto_connect` default false; discovery сети отсутствует. Никаких
  reconnect-попыток к незаданным hosts.

### 9.2. Subscriptions/cursor/gap

- Подписки R8b — это Core-managed логические потоки на remote connector
  (`events.subscribe` + `events.poll` с cursor), а не публичный listener.
  Durable cursor per `(host_id, stream)` хранится в существующем
  `event_cursors` (`save_cursor`/`load_cursor`, ключ вида
  `r8b:<host_id>:<stream>`); `journal_epoch` хранится в `r8b-state.json` и
  сверяется при reconnect. Dedupe по `event_id` (как `EventLog`) защищает от
  повторной доставки после reconnect.
- При reconnect Core повторяет subscribe с последним подтверждённым cursor;
  connector отдаёт события строго после cursor. Если epoch изменился или
  запрошенный cursor вытеснен из bounded journal — `CursorGap`/`resync`
  (событие `gap`/`resync_required`, повторная загрузка inventory/detection),
  без молчаливого продолжения с дырой. `CursorGap` клиенту отдаётся
  типизированно; scoped replay фильтрует среды/права по grant.
- События remote Task/адаптеров проверяются по scope/grant и нормализуются
  существующими контрактами; новые R8b DTO не меняют legacy `EventEnvelope`/
  `EventPayload` и `EVENT_PROTOCOL_VERSION`. Клиентские `/v1/events` и R9 UI
  не переделываются: remote-aware клиент читает новый R8b events route
  (finite replay + cursor/gap), live-follow остаётся вне R8b.
- На disconnect/reconnect remote-события не теряют scope: событие с чужим
  environment/session/task отклоняется до записи; unauthorized events не
  попадают в Core EventLog/журнал.

## 10. API и SDK (additive, versioned)

Все новые routes — на существующем loopback Core, bearer auth как в
`api.rs:757`; дополнительно проверяются R8b grants. Нет новых listener/портов.
Base версия R8b: `R8B_API_VERSION="r8b/1"`; handshake protocol `r8b/1`;
неизвестная major версия → `INCOMPATIBLE_VERSION`. Capability negotiation:
`/v1/r8b` (и additive запись в `/v1/capabilities`) возвращает
`remote_hosts`, `ssh_transport`, `remote_runtime_inventory`,
`remote_container_observe`, `remote_adapter_relay`,
`remote_dispatch_journal`, `remote_subscriptions`, `reconnect`;
явно `false`: `remote_container_mutation`, `remote_probe_exec`,
`remote_mcp`, `multi_user`, `public_listener`.

| Route | Назначение |
|---|---|
| `GET /v1/r8b` | Версия, capability flags, limits; без конфиг-путей/секретов |
| `GET /v1/remote-hosts` | Список только разрешённых grants hosts + статусы |
| `GET /v1/remote-hosts/{host_id}` | Статус/capabilities конкретного host |
| `POST /v1/remote-hosts/{host_id}/connect` | Явный connect; только operator-конфиг |
| `POST /v1/remote-hosts/{host_id}/disconnect` | Явный disconnect; без удаления данных |
| `GET /v1/remote-hosts/{host_id}/runtimes` | Read-only availability/сводка |
| `POST /v1/remote-hosts/{host_id}/runtimes/refresh` | Read-only refresh inventory |
| `GET /v1/remote-hosts/{host_id}/runtimes/{kind}/containers` | Sanitized remote containers (`external`/`observe`) |
| `GET /v1/remote-hosts/{host_id}/runtimes/{kind}/containers/{container_id}` | Sanitized detail по точному id |
| `POST/DELETE /v1/remote-hosts/{host_id}/runtimes/{kind}/containers/{container_id}/attach` | Opt-in observe attachment; только local observation record |
| `GET /v1/remote-hosts/{host_id}/engines` | Remote adapter discovery/sessions (R7 session.read) |
| `GET /v1/remote-hosts/{host_id}/events` | Scoped finite replay remote stream + cursor/gap |
| Существующие `/v1/tasks`, `/v1/sessions/history`, `/v1/sessions/attach`, ... | Работают для remote `SessionRef` при R8b grants/online; локальные ответы не меняются |

- Existing `/v1/tasks` response может получить только additive optional
  metadata (например, `remote_host_id`); локальные ответы и Task states не
  меняются. Новые remote-specific DTOs (host status, remote events, error
  subcodes) — в новом module `protocol/src/remote.rs` и новых schema-файлах
  `sdk/schema/v1/`; snapshot tests обновляются вместе с типами.
- `EnvironmentKind` получает `RemoteHost` (additive variant) для R8b DTO;
  legacy `/v1/environments` не отдаёт remote kind, поэтому старые строгие
  клиенты, читающие только локальные routes, не ломаются. Новые ошибки
  (например, `IDENTITY_MISMATCH`, `REMOTE_UNAVAILABLE`) — additive `ErrorCode`
  только на новых маршрутах; локальные коды и HTTP-маппинг сохраняются.
- Remote Task create/read использует существующий R7 API и Task lifecycle;
  `POST /v1/tasks` для remote session проверяет remote binding/grant/online
  до atomic Task claim. Никаких новых engine-specific полей в Core.
- R8b state хранится в отдельном `r8b-state.json` рядом с `r8a-owned.json`
  (atomic write, permissions, recovery: in-flight remote attachment →
  interrupted, host state → offline/configured, не online). Registry schema
  остаётся v8; существующие `request_ledger`, `r7_tasks`/`r7_task_meta`,
  `event_cursors` переиспользуются без миграции. Если реализация потребует
  изменения Registry schema, работа останавливается для отдельного
  согласования плана.

## 11. Конкретная карта файлов и работ (один PR)

### 11.1. Файлы/точки расширения

- `Cargo.toml` — добавить workspace members `harnessport-adapter-host`,
  `harnessport-remote-connector`.
- `crates/harnessport-protocol/src/{identity.rs,errors.rs,remote.rs,lib.rs}`
  — `EnvironmentKind::RemoteHost`, R8b DTO/versions/error codes;
  `sdk/schema/v1/` + `crates/harnessport-protocol/tests/schema.rs` — additive
  schema snapshot; `tests/identity.rs` — старые identity keys не меняются.
- `crates/harnessport-adapter-host/` — вынесенный низкоуровневый adapter host
  (manifest/spawn/stdio/limits), без Core/R7 policy; `core/src/plugin_process.rs`
  использует его, сохраняя grants/ledger/attach; `core/src/ports/plugin.rs` —
  без изменения контракта (при необходимости additive transport seam).
- `crates/harnessport-environments/src/{remote.rs,lib.rs}` — R8b host config
  типы (или в core), `SshRemoteTransport`, bounded JSON-line/cursor helper;
  WSL `ConnectorSession`/`ConnectorGrant` не ослабляются.
- `crates/harnessport-remote-connector/{Cargo.toml,src/main.rs,...}` — stdio
  connector: config validation, handshake, allowlist RPC, remote runtime
  provider, adapter relay, dispatch journal, event journal; использует
  `harnessport-adapter-host`, `harnessport-runtimes`,
  `harnessport-environments`, `harnessport-protocol`.
- `crates/harnessport-runtimes/src/lib.rs` (или новый `remote.rs`) — read-only
  sanitized serialization helper для remote inventory/detail; локальные
  validators/executors не ослабляются; никаких remote endpoint в
  `CliRuntimeProvider`/`OperatorExecutor`.
- `crates/harnessport-core/src/remote.rs` (новый) — R8b config/state/host
  supervisor/grants/routes/event subscription manager; `remote_adapter.rs` —
  `RemoteProcessAdapter`; `api.rs` — поля `CoreState`, merge R8b router,
  bearer/loopback; `r7.rs` — выбор local/remote binding в discovery/task/
  history/attach, remote dispatch integration через существующий ledger;
  `lib.rs` — modules; `registry.rs` re-export не меняется.
- `crates/harnessport-core/tests/remote_*.rs` — новые hermetic suites;
  существующие R7/R8a/R2 tests — regression, обновление только для нового
  enum match exhaustiveness, не для изменения поведения.
- `crates/harnessportd/src/{lib.rs,main.rs}` — `R8bConfigFile` +
  `load_r8b_config` (strict, fail-closed, `--r8b-config`), wiring daemon;
  `crates/harnessportd/tests/r8b_daemon.rs` — shipped daemon + fake peer;
  `--help`/docs.
- `docs/R8B_API.md`, `docs/R8B_REMOTE.md`, `docs/R8B_CAPABILITY_MATRIX.md`,
  `docs/reviews/2026-12-30-r8b-evidence.md` — итог после реализации (не в
  текущем PR; сейчас создаётся только этот plan).
- `docs/R8A_*`, `README.md`, `ROADMAP.md` — только ссылки/статус плана; не
  менять фактические R8a limits.

### 11.2. Grouped work packages (без дробления на микрозадачи)

1. **Contracts/config/state:** protocol types + schemas, `R8bConfig` +
   validation/grants, `r8b-state.json`, additive routes/skeleton, auth/
   capability responses, default-deny tests.
2. **Transport + connector:** `SshRemoteTransport` argv/env/pin validation,
   new remote connector crate, `initialize` handshake, fake peer harness,
   identity/foreign-peer tests.
3. **Remote runtime/containers:** connector read-only runtime methods,
   Core `RemoteRuntime` cache/DTO/routes, observe attach/detach, no-mutation
   tests, local validator regression.
4. **Adapter relay + Task dispatch:** extract adapter-host, remote connector
   adapter methods, `RemoteProcessAdapter`, R7 remote discovery/session/task
   routing, dispatch journal + status lookup + at-most-once tests.
5. **Reconnect/subscriptions:** host state machine/backoff, event journal,
   cursor/epoch/gap handling, Core restart/reconnect recovery, scoped event
   tests.
6. **Integration/docs/gates:** daemon wiring/`--r8b-config`, shipped-daemon
   fake peer suite, security canary scan, full local regression gates,
   evidence/report. Один PR, один итоговый отчёт; без промежуточных merge.

## 12. Проверки и доказательства

### 12.1. Hermetic test matrix (обязательно в implementation PR)

Все tests — локальные, без реальных SSH/сети/контейнеров/агентов; transport
подменяется test seam/fake peer, внешние процессы — fake CLI/adapter.
Группы:

1. **Trusted test remote peer:** fake transport + connector peer с pinned
   identity; handshake, inventory, detail, adapter detection/history/session,
   Task send, события, reconnect; проверка positive path и точного argv
   `SshRemoteTransport` без запуска реального `ssh`.
2. **Unsafe/foreign identity:** неверный host key fingerprint/known_hosts,
   missing pin, insecure config/path/метасимволы, неверный
   environment_id/connector_id/host_os/protocol, foreign session/container/
   event ref; fail-closed до adapter/runtime call, state/events без изменений.
3. **Grants/authz:** missing/expired/revoked/cross-environment/installation/
   session/task/container grants → 403/PERMISSION_REQUIRED до remote RPC;
   generation/revocation после `await`; bearer 401; client не может выдать
   grant; remote allowlist нельзя обойти.
4. **Offline/reconnect/replay:** переходы состояний, bounded backoff/
   max_attempts, no retry на identity/auth/incompatible, manual reconnect,
   persisted cursor/epoch через disconnect и Core restart, duplicate dedupe,
   gap/resync, foreign/unauthorized event filtering.
5. **Duplicate request/dispatch count:** fake adapter считает вызовы;
   duplicate Task POST/тот же request_id/retry/reconnect/Core restart/connector
   restart → **dispatch count ровно 1** для одного dispatch_id; conflicting
   payload/dispatch_id → 409/Conflict без вызова; отсутствие journal не даёт
   auto-retry; новый request_id — отдельный dispatch (sanity).
6. **Remote container observe/no mutation:** inventory/detail sanitized;
   attach/detach — local observation, fake runtime log содержит только
   read-only `ps/info`; ноль `create/start/stop/rm/exec`; local
   `CliRuntimeProvider`/`OperatorExecutor` не вызываются для remote routes;
   remote endpoints не проходят local validator.
7. **Secrets/logs:** canary в fake SSH stderr/output, config, adapter errors,
   prompt/history; отсутствие canary в API/events/logs/state/errors/argv;
   permissions state/journal 0600/0700; dispatch journal не содержит текста
   prompt/history; `scan-secrets`/OCR чисты.
8. **Локальные регрессии:** существующие Rust suites (360 tests на базе
   PR #22), Node 84/84, catalog 8/8, OCR tracked-tree, fmt/clippy; R7/R8a
   routes и local standalone движки без изменений; loopback/public-bind
   проверки; `EnvironmentKind`/identity compatibility; отсутствие R8b config
   → daemon не запускает SSH и не меняет локальные ответы.

### 12.2. Gates и честный статус

Ожидаемые команды после реализации (на exact implementation HEAD, логи на
F:): `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D
warnings`, `cargo test --workspace`, `node --test adapters/*/test/*.test.mjs
tools/scan-secrets.test.mjs`, `node daemon/test/catalog.mjs`, `node
tools/scan-secrets.mjs --ocr` на tracked-tree archive (`git archive HEAD`).
В отчёте фиксировать SHA, версии, exit codes, totals и пути логов.

### 12.3. Операционные ограничения implementation PR

- Работать и хранить исходники/логи/артефакты только на `F:`; временные
  hermetic-файлы — только в разрешённых F:-каталогах; пользовательские
  данные/состояние не трогать.
- Сохранить `.gitignore` (включая локальное `.dsh-worktrees/`), stash, hooks,
  существующие worktrees, native configs/credentials/data и живых агентов.
- Не устанавливать/обновлять системные пакеты и инструменты; не запускать
  QEMU/KVM, новые WSL-дистрибутивы/эксперименты, реальные SSH/сетевые
  подключения, сканирование LAN/Internet, открытие портов, Docker/Podman
  действия или изменения `C:`; не использовать платные CI/inference.
- Не удалять существующие ветки/файлы/рабочие каталоги, не делать force-push и
  merge без отдельного разрешения. Push/оформление PR — только после
  локальных gates и отчёта; merge — отдельное решение владельца.
- Перед PR зафиксировать `git status`/diff и убедиться, что R8b-исходники не
  затрагивают локальные незакоммиченные данные; cleanup временных файлов —
  только после показа списка и явного подтверждения.

### 12.4. Definition of done для implementation PR

Все группы §12.1 проходят на exact implementation HEAD; логи и версии
зафиксированы на F:; добавлены docs/evidence и отчёт; локальные R7/R8a/
standalone регрессии зелёные; remote-specific функции работают только при
явном `--r8b-config`; реальные SSH/Docker/Podman/Windows/macOS честно
помечены `BLOCKED / NOT VERIFIED`; R8a Issue #18 OPEN и R9 не начат.
Реализация не мержится без отдельного разрешения владельца.

**BLOCKED / NOT VERIFIED до отдельного разрешения:** реальное SSH-подключение
к любому хосту, установка/запуск remote connector, реальные remote
Docker/Podman inventory/observe attach, реальные remote Engine Adapters/Task
E2E, сетевой relay/reconnect, Windows/macOS transport (в этой среде доступен
только Linux/WSL; Windows/macOS gates — NOT RUN/BLOCKED). R8a native runtime
gate (Issue #18) остаётся OPEN; hermetic R8b tests не являются его закрытием
или production certification. Будущий smoke (после отдельного точного
разрешения): dedicated test host/account, закреплённый fingerprint, только
read-only inventory + observe, без native/user data, с cleanup/rollback и
логом на F:; не выполнять в implementation PR.

## 13. Риски и меры

| Риск | Мера |
|---|---|
| SSH-конфиг/опции/платформенные различия; shell-инъекция в remote command | Абсолютные operator-пути, строгий charset, фиксированная команда, argv-only, security `-o` overrides, fake-argv tests; реальный SSH NOT VERIFIED |
| Relay превращается в удалённое исполнение | Только allowlisted методы/capabilities; connector не принимает пути/команды/endpoints от Core; нет listener/forwarding; remote config allowlist; no engine logic в Core |
| Подмена identity/TOFU/несколько alias | Pinned known_hosts+fingerprint, handshake env/connector/OS/protocol, fail-closed, no auto-trust; uniqueness env_id; тесты foreign peer |
| Утечка секретов/prompt/history через logs/errors/journal | Не читать native credentials; env_clear; sanitize stderr/errors; journal без содержимого; canary + secret scan; permissions 0600/0700 |
| Повторный запуск Task при обрыве | Durable ledger + remote journal до adapter call + duplicate check + no auto-retry + dispatch-count tests; unknown не success |
| Потеря результата/зависший unknown | Явный статус, bounded lookup, ручное решение с новым request_id; не выдавать успех |
| Event dup/gap/order, утечка между средами | Bounded journal, monotonic cursor+epoch, event_id dedupe, gap/resync, scope/grant checks, persisted cursor |
| Схема/совместимость | Registry v8 без изменений; R8b state отдельно; additive routes/schemas/capabilities; legacy local routes/events не расширять remote kind; schema snapshot/regression |
| Remote containers как «граница безопасности» | Только external observe, без mutations/probe exec; явно документировать, что remote host/контейнер не абсолютная security boundary; реальные ограничения NOT VERIFIED |
| Scope creep | R8b не закрывает R8a, не начинает R9/UI/MCP/remote sandbox; один PR и явные non-goals |

## 14. Rollback

- **Default off:** без `--r8b-config` R8b routes не дают доступа, SSH не
  запускается, локальные R7/R8a/сенсоры/движки работают как до PR.
- **Код:** откат единственного PR; Registry schema, request_ledger,
  r7_tasks/r7_task_meta/event_cursors не мигрировались, поэтому локальная БД
  и R8a state остаются совместимыми. `r8b-state.json` и remote dispatch/
  event journals не удаляются автоматически; при откате они остаются для
  аудита/повторного включения и удаляются только по явному решению владельца.
- **Операционный:** `disconnect` всех hosts → останов daemon → убрать hosts из
  `--r8b-config` (или отключить файл) и перезапустить; убедиться, что
  нет SSH/remote connector/adapter процессов. Shutdown/SSH EOF завершает
  spawned connector/adapter children; remote containers/нативные агенты не
  останавливаются и не изменяются. Remote connector binary/config остаются
  operator-owned; Core ничего не устанавливал и не удаляет.
- **Ограничение:** уже отправленный remote adapter Task не отзывается откатом
  (at-most-once: без повторной отправки); его журнал сохраняется. R8a native
  gate/Issue #18 и R9 откатом не закрываются/не запускаются.

## 15. Решение владельца (запрос на принятие — исторический раздел)

> План принят владельцем 2026-12-30 (Issue #23, comment `8210040791`); раздел сохранён как история запроса.

Статус плана на момент запроса — **PROPOSED**. Прошу явно выбрать один вариант:

1. **Принять план как есть** и разрешить после этого один grouped
   implementation PR по §11 с hermetic gates §12 (без реального SSH/сети/
   контейнеров до отдельного разрешения).
2. **Вернуть на правку** с указанием конкретных разделов/решений.
3. **Отложить R8b** (оставить Issue #23/план PROPOSED; R8a Issue #18 OPEN).

До явного ответа владельца исходники R8b не меняются, merge не выполняется,
R9 не начинается. Принятие плана не закрывает обязательный runtime gate R8a
и не является разрешением на native/SSH/container smoke.
