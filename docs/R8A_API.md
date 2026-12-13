# R8a — local container runtimes API (implementation status)

Status: **implemented at contract level, actual runtime gate BLOCKED** — этот
исполнитель не имеет локальных `docker`/`podman`, поэтому native E2E не
выполнялся и не заявляется. Fixture-контракты (оба провайдера, планы и отказы)
покрыты тестами.

## Инварианты

- Read-only инвентарь (`/v1/runtimes`, `/v1/runtimes/{kind}/containers`) никогда
  не выполняет `exec`/`start`/`stop`; сырые inspect/env/mount-секреты наружу не
  выходят.
- Каждое мутирующее действие строится как точный argv-план (`ActionPlan`) и
  исполняется только через `ContainerExecutor`. Реальный исполнитель
  (`ApprovalGatedExecutor`) ничего не запускает: он возвращает
  `APPROVAL_REQUIRED` с точной командой для отдельного согласования владельца.
- External контейнер всегда `origin=external`, `control=observe`: stop/remove
  для него API не предоставляет; attach/detach не меняет lifecycle.
- Owned sandbox имеет durable ownership-запись (`r8a-owned.json` в state dir):
  `owner_pid`, `owner_start`, `request_key`, `profile_id`, `task_id`. При
  рестарте Core записи `created`/`running` помечаются `interrupted`.
- ExecutionProfile: digest-pinned образ, `network=none`, non-root user,
  cap-drop ALL, no-new-privileges, лимиты CPU/RAM/PIDs, mounts только из
  operator-allowlist и только в `/workspace`/`/data`; docker/podman socket,
  `/proc`, `/sys`, `/dev`, `/run/user` запрещены.
- Гранты: `container.probe`, `container.attach`, `sandbox.create`,
  `sandbox.stop`, `sandbox.remove` — scoped по environment, контейнеру и Task.

## Маршруты

| Метод | Путь | Назначение |
|---|---|---|
| GET | `/v1/runtime-providers` | матрица доступности docker/podman (только PATH, без запуска) |
| GET | `/v1/runtimes/{docker\|podman}/containers` | санитизированный инвентарь external контейнеров |
| POST | `/v1/containers/{id}/probe-plan` | точный read-only probe-план (`docker exec … --version`) |
| POST/DELETE | `/v1/containers/{id}/attach` | observe-сессия / detach (lifecycle не меняется) |
| GET | `/v1/execution-profiles` | разрешённые профили и allowlist mounts |
| POST/GET | `/v1/sandboxes` | создание (idempotent по `request_key`) / список |
| GET/DELETE | `/v1/sandboxes/{id}` | чтение / удаление записи или owned контейнера |
| POST | `/v1/sandboxes/{id}/approve` | исполнение точного сохранённого плана по `plan_digest` |
| POST | `/v1/sandboxes/{id}/stop` | остановка owned sandbox |

Все ответы помечены `"native": "NOT_VERIFIED"` там, где это относится к
реальному runtime.

## Ошибки

`401` — нет токена; `403` — нет grant или `APPROVAL_REQUIRED` (тело содержит
точный план); `409` — конфликт идемпотентности или чужой owner; `501` —
профиль/подкоманда не сконфигурированы; `400` — невалидный ввод.

## Ограничения

- Реальное создание/остановка/удаление контейнеров и `exec`-probe требуют
  отдельного согласования точного плана (см. `docs/R8A_CONTAINERS.md`).
- `POST /v1/sandboxes` только планирует; исполнение — `approve` с точным
  `plan_digest`, которое выполняет сохранённый argv и обновляет ownership
  (`planned → created → running`). При дефолтном `ApprovalGatedExecutor` approve
  возвращает `APPROVAL_REQUIRED`; реальное исполнение возможно только при
  `--r8a-config` с `"allow_real_execution": true` и на хосте с runtime.
- `stop`/`remove` исполняются настроенным executor-ом и в дефолтной
  конфигурации также возвращают `APPROVAL_REQUIRED` с планом.
- Docker Desktop host-network и кросс-контекстная дедупликация Windows/WSL
  демонов не проверены; не заявляются.
- Native engine provisioning внутри контейнера не реализовано.
