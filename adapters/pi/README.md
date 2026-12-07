# Pi Engine Adapter (R4)

Независимый read-only адаптер штатного Pi (`@earendil-works/pi-coding-agent`).
Не запускает native Pi, не пишет JSONL, не меняет Pi/Skills/Extensions/модели.

## Контракт

- Manifest: `manifest.json`, `sdk_api=1`, engine `pi`, IPC line JSON-RPC.
- Методы: `initialize`, `detect`, `listSessions`, `getHistory`, `watchSession`,
  `shutdown`. `sendMessage` → `UNSUPPORTED` (read-only).
- `SessionManager.listAll` + `open` — только чтение; проекты и сессии
  нормализуются в scoped `SessionRef` (environment из запроса, installation
  задаётся `HARNESSPORT_PI_INSTALLATION`, default `pi`).

## Конфигурация

| Переменная | Назначение | Default |
|---|---|---|
| `HARNESSPORT_PI_SESSIONS` | разрешённый корень сессий | `~/.pi/agent/sessions` |
| `HARNESSPORT_PI_ENVIRONMENT` | trusted environment binding; без него чтение запрещено | — |
| `HARNESSPORT_PI_INSTALLATION` | installation id | `pi` |
| `HARNESSPORT_PI_SDK` | явный путь/пакет SDK | package import → `~/.local/lib/node_modules/.../dist/index.js` (Linux), `%APPDATA%\\npm\\...` (Windows) |

Отсутствие SDK/корня → typed `NOT_INSTALLED`; несовместимый SDK/версия
сессии → `INCOMPATIBLE_VERSION`; чужой scope → `PERMISSION_REQUIRED`.
Неизвестный cursor → `CURSOR_GAP`; неизвестный leaf → `SESSION_NOT_FOUND`.

## История и ветки

`getHistory` возвращает выбранную ветку (`leafId`, default — текущий leaf):
`messages` (только text-блоки), полный `entries` (id/parentId), `tree`,
`branches` (узлы с >1 child). Tool/thinking не выдаются за текст.

`watchSession` — bounded read-only snapshot JSONL после `cursor` (entry id),
не live bridge. `mode=file-snapshot`; неизвестный cursor → `CURSOR_GAP`.

Discovery использует собственный bounded preflight (regular files, no symlinks,
depth 3, 5000 files, 64 MiB/file); SDK `open` вызывается только после повторной
проверки canonical path/identity/size. Пропуски видны в `skipped`.

## Ограничения

- Реальный native prompt/resume не поддержан; Pi CLI не запускается.
- Секреты/auth/models/extensions не читаются и не логируются.
- macOS и Windows native Pi E2E не проверены; проверены Linux SDK smoke и
  синтетические фикстуры на обеих ОС.
