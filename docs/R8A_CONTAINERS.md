# R8a — локальные контейнерные runtime: сценарии и план проверки

Status: **implementation ready, actual runtime BLOCKED on this host**
(`docker`/`podman` не найдены ни в WSL, ни в Windows). Ниже — точный план
проверки, который требует отдельного согласования владельца до любого
мутирующего вызова или `exec`.

## Сценарии

- **A — Core в контейнере.** `packaging/container/Dockerfile`, `compose.yaml`:
  non-root 65532, `read_only`, `cap_drop: ALL`, `no-new-privileges`, tmpfs
  `/tmp`, named volume для state, никаких host home/socket mounts. Core слушает
  loopback внутри контейнера; на Linux доступ только через `network_mode: host`.
- **B — Owned sandbox для новой Task.** `POST /v1/sandboxes` с digest-pinned
  профилем; план содержит `--network none`, `--cap-drop ALL`,
  `--security-opt no-new-privileges`, лимиты CPU/RAM/PIDs, non-root, mounts
  только из allowlist. Реальный create/start — после согласования.
- **C — External agent container.** Read-only инвентарь → `attach` (observe) →
  `probe-plan`. Lifecycle не меняется: stop/remove/recreate недоступны.

## Матрица доступности (фактическая)

| Runtime | WSL | Windows | External | Owned sandbox |
|---|---|---|---|---|
| docker | не найден | не найден | NOT_VERIFIED | BLOCKED |
| podman | не найден | не найден | NOT_VERIFIED | BLOCKED |

## План проверки (требует согласования)

1. Runtime: Docker Engine ≥ 27 (rootless предпочтительно) либо Podman ≥ 5.
2. Образы: только `@sha256:` digest; скачать заранее, сеть sandbox — `none`.
3. Команды (точные argv формирует Core, см. `ActionPlan`):
   - A: `docker compose -f packaging/container/compose.yaml up --build -d`, затем
     `curl 127.0.0.1:41801/v1/health`, `docker compose down`.
   - B: `POST /v1/sandboxes` → согласовать argv → выполнить create/start → `GET`,
     `POST /v1/sandboxes/{id}/stop`, `DELETE /v1/sandboxes/{id}`.
   - C: `GET /v1/runtimes/docker/containers` → `attach` → `probe-plan` →
     согласовать exact `docker exec` → `DELETE /v1/containers/{id}/attach`.
4. Ресурсы: ≤1 CPU, ≤512 MiB, pids ≤64 на sandbox; один контейнер за прогон.
5. Хосты: только этот хост; внешняя сеть, LAN-скан и remote endpoints — нет.
6. Cleanup: удаляются только созданные в прогоне контейнеры/том; чужие не
   трогаются; worktrees/stash/кэши не удаляются.
7. Откат: `docker rm`/`podman rm` созданных контейнеров, `docker compose down -v`
   для тома прогона A.
8. Стоимость: инфраструктурная; платных API-вызовов нет.

## Что уже проверено без runtime

- Оба провайдера: argv/флаги, отказ root/network/непинованного образа/mount
  вне allowlist и socket-путей — unit-тесты `harnessport-runtimes`.
- API: auth, grants, observe-only attach/detach, probe-план без исполнения,
  idempotency, ownership и recovery после рестарта, `APPROVAL_REQUIRED` с точным
  планом — `crates/harnessport-core/tests/r8a_api.rs`.
- Реальные docker/podman вызовы: **NOT VERIFIED / BLOCKED**.
