# Проверено: этапы 0–5

Дата: 2026-11-23 21:10 — 2026-11-24 00:45 (+10, Asia/Vladivostok).
Окружение: DSH 0.2.2-rc.3, Node v22.23.5, DSH_HOME=~/.dsh.
Профиль: `~/.dsh/profiles/dsh-wsl`, создан из шаблона `sdk`
(bundles: `@deepseek-ai/dsh-base`, `@deepseek-ai/dsh-sdk-app`).
Конфиг профиля: `profiles/dsh-wsl.patch.yml` (копия — в профиле).

## Команды

1. `dsh --profile dsh-wsl --from-default-profile sdk` → `EXIT=0`.
   Созданы `package.json`, `cordis.yml`, `cordis.patch.yml`, `pnpm-workspace.yaml`.

2. `dsh --profile dsh-wsl --help` → `EXIT=0`.
   Вывод: `Usage: dsh --profile sdk [options]` — бандл жив.
   Имя `sdk` в справке берётся из конфига `dsh-sdk-app` (`profile: sdk`),
   а не из имени профиля; на работу не влияет.

3. Перехватчик и клиент:
   `node daemon/test/probe.mjs` (127.0.0.1:41731)
   `DSH_WSL_GW_KEY=probe-key node daemon/test/initialize.mjs` → `CLIENT_EXIT=0`.
   Санитизированные доказательства: [probe.log](daemon/test/probe.log) (только поля
   запроса), [initialize.log](daemon/test/initialize.log) (только id/method/тип события).
   Сырые тела и контекст запросов не сохраняются.

## Что пришло по stdio JSON-RPC

    initialize   → {"serverInfo":{"name":"deepseek-harness-sdk-runtime","version":"0.0.1"}}
    session/prompt → {"messageId":"68bc9ea9-710f-4ea4-bc1c-66e9b3a7974f"}
    session.event  → permission/preset, sandbox/mode, approval/policy,
                     agent/inbox/spliced, turn/start, step/start, system/message,
                     user/message ×5, request/header, request/context,
                     session/title, assistant/message (text: "pong"), step/end, turn/end
    session.status → running → idle
    shutdown       → {}

## Тело запроса к апстриму (перехвачено, 52 305 байт)

    POST /v1/chat/completions
    {"model":"dsh-wsl-test","messages":[{"role":"system",...},{"role":"user",...}...],
     "stream":true,"stream_options":{"include_usage":true},
     "tools":[{"type":"function","function":{"name":"...",...}}, ...]}

- Роль инструкции: `"role":"system"` — ровно один system, дальше 5 user.
- Поле лимита: `max_completion_tokens`; поля `max_tokens` в теле нет.
- Инструменты: массив `{"type":"function","function":{name, description, parameters}}`,
  31 инструмент.
- `reasoning_effort` / `reasoningEffort` в теле отсутствуют.
- `request/context` подтвердил: provider `dsh-wsl-gw`, model `dsh-wsl-test`,
  contextWindow 1 000 000 (= DEFAULT_CONTEXT_WINDOW).

## Гипотезы §4 SPEC

| Гипотеза | Статус | Доказательство |
|---|---|---|
| профиль поднимается и отвечает на initialize | закрыта | result initialize |
| handshake с фиктивным `apiKeyEnv` | закрыта | `DSH_WSL_GW_KEY=probe-key`, реальный ключ не нужен |
| минимальная запись `models: [{id}]` принимается | закрыта | id-only запись отработала, name/contextWindow не требуются |
| реальное тело совпадает со статическим разбором | закрыта частично | роль и имя поля лимита совпали; проверен формат tools |
| мёртвая client-половина плагина не мешает host | не проверялась | относится к этапу 5 |

## Роль инструкции (правка из брифа)

Наблюдение `"role":"system"` совпадает с правкой: каталожного совпадения нет,
`reasoningEfforts` не задан → `model.reasoning = false` → system.
`developer` появится только при `reasoning = true` (каталожное совпадение или
объявленные `reasoningEfforts`) и `compat.supportsDeveloperRole ≠ false`.
Отключать уровни ради роли не нужно.

## Окружение и ловушки

- `dsh` перезаписывает `~/.dsh/profiles/<name>/cordis.yml` при каждом запуске.
  Под песочницей `workspace-write` boot падает с `EROFS`; этап 0 выполнялся
  с полным доступом.
- В окружении сессии DSH уже есть `DSH_PROFILE=web`. Клиент, берущий имя
  профиля из этой переменной, молча загружает web и падает на занятом порту
  3080. В [initialize.mjs](daemon/test/initialize.mjs) имя профиля теперь
  берётся из `PROBE_PROFILE` (дефолт `dsh-wsl`).

## Приватность

- Перехватчик по умолчанию печатает только поля: модель, stream, роли сообщений,
  имя поля лимита, tools (имена), reasoning-поля. Содержимое сообщений не выводится.
- Сырое тело — только при `PROBE_FULL=1`; в теле системный промпт и
  пользовательские инструкции (`~/.dsh/AGENTS.md`), поэтому в файлы проекта его
  писать нельзя.
- Собранные на этапе 0 сырые логи заменены выборочными полями (`probe.log`,
  `initialize.log`); `daemon/test/*.raw.log` — в `.gitignore`.

## Вывод

Этап 0 пройден: профиль `dsh-wsl` поднимается, initialize отвечает,
session.event доходит, session/prompt принимается, тело запроса перехвачено.
Фундамент этапа 2 (профиль `sdk` + демон) подтверждён.

## Этап 1 — профиль зафиксирован (2026-11-23)

Команда: `dsh --profile dsh-wsl --dump-config` → `EXIT=0`.

baseURL переведён на будущий демон: `http://127.0.0.1:41800/v1`
(порт-заглушка до этапа 2). В дампе, строки 83–93:

    - id: llm-pi-ai
      name: '@deepseek-ai/dsh-llm-pi-ai'
      config:
        providers:
          dsh-wsl-gw:
            displayName: DSH WSL Gateway
            api: openai-completions
            baseURL: http://127.0.0.1:41800/v1
            apiKeyEnv: DSH_WSL_GW_KEY
            models:
              - id: dsh-wsl-test

Критерий приёмки выполнен: в дампе виден наш провайдер и наш список моделей.
Эталон конфига — [profiles/dsh-wsl.patch.yml](profiles/dsh-wsl.patch.yml),
копия лежит в профиле. Список моделей статический — решение §8, вариант A;
`dsh-wsl-test` — заглушка до появления реального списка.

## Этап 2 — демон-шлюз (2026-11-23, обновлено 2026-11-24)

Команда: `node daemon/test/smoke.mjs` → `STAGE2 OK (22/22)`, `SMOKE_EXIT=0`.

Проверенные инварианты:
- токен в файле с режимом 0600 (проверка на нативной ФС; `/mnt/f` — DrvFs,
  POSIX-режимы не хранит);
- `GET /` без токена → 401, с неверным токеном → 401,
  с верным → 302 + `Set-Cookie: HttpOnly; SameSite=Strict`;
- гейтвей: `POST /v1/chat/completions` без Authorization → 401, с неверным
  Bearer → 401; мок апстрима не получил ни одного запроса (hits=0);
- per-run ключ: демон генерирует секрет и передаёт его ребёнку через
  `DSH_WSL_GW_KEY`; верный `Bearer` → 200, апстрим получил ровно один запрос
  с серверным токеном (`Bearer mock-real-key`, не клиентским), SSE проброшен;
- до аутентификации процесса `dsh --profile dsh-wsl` в списке процессов нет,
  после — есть;
- WebSocket без cookie → 401, чужой Origin → 403,
  `sec-fetch-site: cross-site` → 403;
- верные Origin+cookie → 101, затем `ready`; initialize прошёл
  (`[dsh] initialize -> {"serverInfo":...}`);
- `UNKNOWN_MODEL`: демон с `DSH_WSL_MODEL=no-such-model` отдаёт
  `error {code:"UNKNOWN_MODEL"}` (pi-ai: «has no configured model»);
- после SIGTERM демона дочерний dsh снят.

Реализация: [server.mjs](daemon/src/server.mjs) (HTTP + WebSocket без
зависимостей), [dsh.mjs](daemon/src/dsh.mjs), [upstream.mjs](daemon/src/upstream.mjs).
Порт демона 41800 — совпадает с baseURL в профиле.
Не проверено: реальный апстрим и токен аккаунта (этап 4) — тест работает с моком.

## Этап 3 — транспорт, версия, маппинг (2026-11-24)

Вендорен `JsonRpcLineTransport` из `@deepseek-ai/dsh-sdk-protocol` 0.2.2-rc.3
(MIT) в [transport.mjs](daemon/src/transport.mjs): TS-типы удалены, поведение
сохранено, экспортируется `VENDORED_FROM`.

Проверка версии при старте: `assertDshVersion()` читает `dsh --version`;
несовпадение → `FATAL` и exit 1 (проверено подставным dsh 9.9.9).

Маппинг §6.2 в [server.mjs](daemon/src/server.mjs):
- `assistant/message` → `text`, `thinking`;
- `tool/call` → `tool_call {id,name,arguments}`;
- `tool/result` → `tool_result {id,text,isError,reason}`;
- `turn/end` → `final {reason}`;
- `session.status` → `status {running|idle}`;
- `approval/request` → `approval_request {id,toolName,reason}`;
  `answer {approvalId,outcome}` возвращается в DSH как `ApprovalRequestResult`.

Прогон: `node daemon/test/events.mjs` → `STAGE3 OK (9/9)`: session, text,
thinking, tool_call (bash), approval_request, tool_result, final (completed),
два запроса к апстриму, сессия в изолированном `DSH_HOME`. Мок апстрима
двухшаговый (tool call → ответ после результата); approval отклонён клиентом
(`rejected`). Тест поднимает отдельный `DSH_HOME` в `/tmp` (симлинки на
`profiles`, `AGENTS.md`, `.credentials.yaml`), поэтому общий `~/.dsh/sessions`
не трогается, а тестовый каталог удаляется целиком.

Ограничение: `cancel` реализован остановкой ребёнка, отдельным прогоном
не проверялся.

## Этап 4 — фронтенд (2026-11-24)

Файлы: [index.html](frontend/index.html), [app.js](frontend/app.js),
[styles.css](frontend/styles.css). Демон отдаёт их после cookie-auth
(`GET /` без cookie → 401, с cookie → HTML; ассеты так же).

Экраны и протокол:
- вход: кнопка «Подключиться», после неё открывается WS;
- шапка: статус, выбор модели, лимиты 5ч / неделя / месяц;
- лента: `text`, `thinking`, `tool_call`, `tool_result`, `approval_request`
  (кнопки «Разрешить один раз» / «Отклонить»), `final`, `error`;
- подтверждение не теряется при обрыве WS: кнопки остаются рядом с подсказкой,
  демон хранит pending approval и переотправляет его после reconnect;
  при замене сокета (новый WS при живом старом) pending переносится
  **до** `destroy()`, иначе close старого сокета добавлял его после replay.
  UI склеивает повтор по `approvalId`: одна карточка и одни кнопки, после
  решения кнопок не остаётся. Регрессионный шаг проверен откатом фикса:
  без переноса падает «замена сокета: approval повторён»;
- демон шлёт `ready {model, models}` и `limits`; выбор модели — `{type:'model'}`,
  демон перезапускает dsh под неё (initialize привязан к модели на процесс);
- сессия: демон переиспользует `sessionId`, поэтому reload UI не создаёт новую.

Проверка: `node daemon/test/browser.mjs` → `UI OK (38/38)`, headless
Chrome 156 через CDP. PASS: вход, онлайн, модель `dsh-wsl-test`, лимиты «—»
и пояснение от демона (текст из env-фикстуры; до подключения пояснения нет), thinking, text,
tool_call (bash), approval, отказ, tool_result, final (completed), модель
в теле запроса к апстриму совпала с выбранной, reload → тот же `sessionId`.
Скриншот — [stage4-ui.png](stage4-ui.png).

Лимиты пока `—`: в DSH 0.2.2-rc.3 нет API окон 5ч/нед/мес. Проверено по коду
`dsh-deepseek-account`: доступны OAuth-грант, профиль, баланс кошелька
(recharge/bonus) и уведомления; `usageUrl` — внешняя страница
`platform.deepseek.com/usage`. SDK-профиль эти RPC не отдаёт. Токен Chat
Completions к лимитам отношения не имеет.

Ключ апстрима задаётся только локально: `DSH_WSL_UPSTREAM_KEY` или файл
`STATE/upstream.key` с правами 0600; чужой режим — FATAL. Проверка:
`node daemon/test/upstream-key.mjs` → `UPSTREAM-KEY OK (7/7)` (env важнее файла,
0644 → отказ и exit 1, ключ не логируется).
Смена модели на живом прогоне перезапускает dsh; приёмочный кейс — выбор до
отправки, переключение на лету отдельным прогоном не проверялось.

## Этап 5 — магазины плагинов (2026-11-24)

Backend-каталог (DSH):
- [tools/catalog.mjs](tools/catalog.mjs) — генератор `index.json` (format 1):
  включает пакеты с `dsh.bundle.patch` и без `dsh.client`, пишет
  `metadata.category: backend`, `labels: [no-ui]`, `engines.dsh/node`.
- Проверка: `node daemon/test/catalog.mjs` → `CATALOG OK (8/8)`. На реальной
  установке 91 пакет с `dsh.client`, 20 backend; в индексе ровно 20, клиентские
  не попали.
- Демон отдаёт каталог `GET /api/backend-catalog` (cookie-auth); в UI карточка
  с командой `dsh plugin --profile dsh-wsl add <name>`.

Frontend-каталог (свой):
- формат `frontend/plugins/<id>/manifest.json`: `{id, name, version, compat.frontend, entry}`;
  загрузчик в `app.js` делает dynamic import, вызывает `activate({mount})`,
  хранит установленные в localStorage, снятие удаляет mount; совместимость
  проверяется по `compat.frontend` (^1.x).
- пример — [hello](frontend/plugins/hello/manifest.json); демон отдаёт
  `GET /plugins/index.json` и `/plugins/<id>/<file>` (cookie-auth).

Проверка в браузере: `node daemon/test/browser.mjs` → `UI OK (38/38)`:
чат-сценарий, замена сокета при живом старом (approval перенесён), разрыв WS
и повторное подтверждение, открытие магазина,
backend без client, `backend · no-ui`, установка/снятие фронтенд-плагина,
reload с тем же `sessionId`. Скриншоты — [stage4-ui.png](stage4-ui.png),
[stage5-store.png](stage5-store.png).

Ограничения: установка backend-плагина в UI не автоматизирована — показывается
команда `dsh plugin`; в браузерном тесте backend-индекс — фикстура, реальный
индекс проверен отдельным прогоном генератора. Смешанные пакеты
(`dsh.client` + `bundle`) фильтр исключает; загрузка их host-части без
client-половины не проверялась.

## Реальный маршрут (2026-11-24)

`dsh-wsl` по умолчанию поднимает provider `cliproxy` (proxy.zdeo.ru) — тот же,
что в профиле `web`; ключ берётся из `CLIPROXY_API_KEY` окружения и в чат не
попадает. Проверка аккаунта DeepSeek (`deepseek-account`): initialize и listing
2 моделей проходят, запрос завершается `402 Insufficient Balance`
(`ACCOUNT_QUOTA`), поэтому публичный аккаунт не используется.

Реальный вызов CLIProxy не проверен: ключа в окружении теста нет.
`node daemon/test/real.mjs` — opt-in сценарий с боевыми значениями по умолчанию
(`cliproxy` / `gpt-6.2-sol`). Без `CLIPROXY_API_KEY` он печатает `REAL SKIP`
до старта демона и завершается с кодом 0.
Тестовый маршрут (`dsh-wsl-gw` + мок) остаётся: smoke 22/22, events 9/9,
browser 38/38.

## Тестовая изоляция

`smoke.mjs`, `events.mjs` и `browser.mjs` создают уникальный корень через
`mkdtempSync` и удаляют только его; `events` и `browser` дополнительно
поднимают изолированный `DSH_HOME` внутри корня. Общий `~/.dsh/sessions`
не читается и не чистится — параллельный прогон не может задеть чужие сессии.



## Надстройка над web-профилем (2026-11-24)

Решение: UI подключается к уже запущенному `dsh web`, а не спавнит свой профиль.
Авторизация — штатная: токен из стартового URL (`dsh web` печатает
`http://127.0.0.1:3080/?token=...`), вход `GET /?token=` даёт HttpOnly-cookie.
Клиент демона берёт токен из `DSH_WEB_TOKEN` или файла
`~/.dsh/dsh-wsl/web-token` (0600), журнал не читает.

Два канала:
- unary: `POST /api/<method>` с телом
  `{type:'client-request', rpcId, method, payload}`, payload — `{args:{_request:{}}}`;
  ответ `{type:'server-response', rpcId, result:{ok, value|error}}`;
- stream: WebSocket `/api/remote.mux`, кадры
  `{type:'open', streamId, endpoint, payload}` → `item`/`error`/`end`.

Проверено живьём: `session/list` вернул 216 сессий, текущая сессия `running`.
Клиент и тест переведены на стандартный `ws`; unary вынесен в `webRpc()`,
mux оставлен только для стримов. Тест повторяет поведение живого DSH (mux
отклоняет `session/list`) → `WEB-CLIENT OK (10/10)`; живой `webRpc` вернул
216 сессий.

## UI на web-профиле (2026-11-24)

Демон отдаёт UI три вещи:
- `GET /api/sessions` → `session/list` через `webRpc` (живой прогон: 216 сессий);
- `web_watch` по WS → mux-стрим `session/follow` (payload `{args:{request:{address:
  {kind:'session', sessionId}, assistantStream:true}}}`, первый кадр `snapshot`);
- `POST /api/prompt` и `web_prompt` → unary `session/prompt` (payload
  `{args:{request:{requestId, sessionId, mode:'queue', content:[{type:'text'}]}}}`).

`webRpc` проверяет `type === 'server-response'`, совпадение `rpcId` и булев
`result.ok`; иначе ошибка. Регрессия на это: `WEB-CLIENT OK (14/14)`.
Браузерный тест после добавления панели: `UI OK (42/42)` (включая авто-подписку
после загрузки списка, prompt в выбранную сессию и переподписку при смене).
Живая проверка через UI: `node daemon/test/web-live.mjs` создаёт новую сессию,
открывает наш UI в headless Chrome, ждёт авто-подписку, отправляет prompt
«Сколько будет 7 + 5? Ответь только числом.» и после `turn/end` требует ровно
одну строку ассистента с текстом `12` (в промпте его нет; черновик дельт
заменяется финальным сообщением, поэтому нет «1212») → `WEB-UI OK (9/9)`.
Прогон через локальную сторону обратного форварда: `DSH_WEB_BASE=http://127.0.0.1:18080`
— тот же зелёный результат. Проверка дедупликации строгая: ровно одна assistant-строка, текст
`12`, и с неё снят класс `draft` (иначе тест не проходит). Скриншот
Скриншот с живого профиля снят с прокруткой к ответу (виден один `12`), но в
репозиторий не входит: на нём реальные id сессий и пути. Живые снимки лежат вне
поставки, в `/mnt/f/_tmp/dsh-wsl-live-shots/`.
Программа локальная: внешние хосты не используются и не проверяются. Внешний
доступ к web-профилю — вне зоны проекта; демон и UI работают на этой машине. Текущие сессии не затрагивались.

Попутно найден баг WS-сервера демона: длина кадра кодировалась только 16 битами,
и кадры больше 64 КБ (например `request/header`) рвали поток — клиент получал
обрезанный JSON. Исправлено: расширенные длины 126/127. Смоук после фикса:
`STAGE2 OK (22/22)`.

Разные методы ждут разные поля payload: `session/list` — `_request`,
`session/create`, `session/prompt`, `session/follow` — `request`.

## Запуск одной командой (2026-11-24)

`./run.sh` с реальным токеном: печатает URL, `/api/sessions` через демон
отвечает 200. Отказы проверены: занятый порт → exit 1 с сообщением; файл
токена с правами не 0600 → exit 1. Режим локальный, внешние адреса не
используются; `DSH_WSL_NO_OPEN=1` отключает открытие браузера.

Сквозной локальный тест `node daemon/test/run-e2e.mjs` (без
`DSH_WSL_NO_OPEN`): `run.sh` вызывает опенер (`DSH_WSL_OPENER`), Chrome
открывает UI, UI подключается к демону (статус «онлайн»), список сессий WSL
загружается (239), ожидаемая сессия `session-f7fb9f94…` видна в списке →
`RUN-E2E OK (8/8)`; снимок этого прогона тоже живой и в поставку не входит.

## Chrome и Яндекс.Браузер одновременно (2026-11-25)

`./run.sh` печатает URL с `&auto=1`: UI сам подключается и сам грузит список
сессий. Демон теперь держит несколько клиентов: `clients` — Set, события и
запросы подтверждений рассылаются всем, ответ принимается от любого, `dsh`
останавливается только когда уходит последний клиент.

Проверено на Windows: Chrome и Яндекс.Браузер открыты одновременно на одном
демоне (`127.0.0.1:41816`), оба загрузили список (2 записи `[web] sessions 239`),
число авторизаций стабильно за 5 секунд (2 → 2, без шторма переподключений).
Скриншот с двумя браузерами снят с живого профиля и в поставку не входит.
Смоук `22/22`,
браузерный тест `42/42`.

## Подтверждения при нескольких клиентах (2026-11-25)

`pendingApprovals` общий, но доставка, повтор при подключении и приём ответа
фильтруются по `sessionId` клиента; после решения всем клиентам этой сессии
уходит `approval_resolved`, карточка в других окнах помечается «решено в
другом окне».

`dsh` не останавливается, пока есть ожидающее подтверждение; остановка после
ухода последнего клиента отложена на 1 с, чтобы переподключение не убивало
ход. Регрессия в браузерном тесте: все клиенты отключены при ожидающем
approval → `dsh` жив → после reconnect approval повторён и решение завершает
ход. `UI OK (50/50)`, смоук `22/22`, web-клиент `14/14`.

## Версия и автозапуск (2026-11-25)

`VERSION` = 0.1.0; `./run.sh --version` печатает версию, демон пишет её в лог.
`tools/build-artifact.sh` собрал `dist/dsh-wsl-0.1.0.tar.gz` (VERSION внутри,
sha256 рядом). Юнит автозапуска генерируется из абсолютного пути репозитория:
`packaging/install-autostart.sh --dry-run <файл>` → `systemd-analyze verify`
на пути с пробелами, exit 0.

Тесты: смоук `22/22`, web-клиент `14/14`, браузерный `50/50`, сквозной запуск
`RUN-E2E OK (8/8)`. Токен web-профиля к этому моменту сменился (вход 401) —
файл `~/.dsh/dsh-wsl/web-token` обновлён из стартового вывода `dsh web`;
сам `dsh web` не перезапускался.

## Установка backend-плагина из UI (2026-11-25)

В магазине у backend-плагина кнопка «Установить» → `POST /api/backend-install`
с именем из индекса (не из индекса — 404). Демон запускает
`dsh plugin --profile dsh-wsl add <source|name>` (бинарь можно переопределить
`DSH_WSL_PLUGIN_BIN`), возвращает `{ok, code, output}`.

Проверено: `BACKEND-INSTALL OK (4/4)` — реальный CLI dsh в изолированном
`DSH_HOME` ставит локальный пакет, зависимость появляется в
`profiles/dsh-wsl/package.json`; неизвестное имя → 404. UI-путь в браузерном
тесте (фейковый CLI): `UI OK (51/51)`.

## Смена модели с сохранением истории (2026-11-25)

`switchModel` после перезапуска ребёнка вызывает `session/resume` с текущим
`sessionId`; если сессии ещё нет на диске, resume пропускается с записью в лог.
Промпт теперь ждёт `ensureDsh()`, иначе после переключения он падал с
«SDK server is not initialized».

E2E `daemon/test/model-switch.mjs`: две модели в тестовом профиле, первый ход
получает ответ, модель меняется, второй запрос к моку содержит и текст первого
промпта, и ответ ассистента → `MODEL-SWITCH OK (9/9)`.

## Сбой resume при смене модели (2026-11-25)

`session/resume` пропускается только при подтверждённой ошибке
`session "<id>" not found`; любой другой сбой (например, EACCES на каталоге
сессии) пробрасывается клиенту как `error`, а не выдаётся за успех.

Регрессия в `daemon/test/model-switch.mjs`: каталог сессии делается
нечитаемым, переключение модели → клиент получает `EACCES: permission denied`,
после восстановления прав ход и история работают → `MODEL-SWITCH OK (11/11)`.

## Полировка UI (2026-11-25)

Лента web-сессии: служебные кадры больше не показываются сырым JSON — у строки
есть тег типа (`SNAPSHOT`, `SESSION/TITLE`, `USER/MESSAGE`, …) и читаемое
описание (id сессии, cwd, время; заголовок; текст сообщения). Строки
`step/start`, `step/end`, `turn/end` не засоряют ленту. Ответ ассистента —
карточка с автопрокруткой, черновик помечен курсором.

Список сессий: подсказка показывает «сессий: N, активных: M», у каждого пункта
в `title` — id и cwd. Стили `#web-bar`, `#web-log`, `.web-line` добавлены в
`frontend/styles.css`. Скриншот [ui-polish.png](ui-polish.png) снят браузерным
тестом на моке (вымышленные сессия, путь и сообщения), живых данных в нём нет.
`UI OK (65/65)`.

## Демо на мок-профиле и allowlist скриншотов (2026-11-25)

`node tools/demo-mock.mjs --port 41860 --open` поднимает фальшивый web-профиль
и демон с двумя вымышленными сессиями (`demo-1`, `demo-2`): снапшот, заголовок, сообщение
пользователя, поток и ответ `12`. Новое сообщение из UI мок принимает и
отвечает в тот же поток («Демо-ответ N: принял …»), поэтому ленту можно
проверять вживую. История у каждой сессии своя и переигрывается при повторной
подписке: переключение `demo-1` ↔ `demo-2` не смешивает ленты.
Повторное нажатие «Сессии web» сохраняет выбранную сессию и возвращает её ленту;
тест ждёт новый ответ списка (подпись опции меняется), уникальную метку времени
в строке снапшота именно `web-2` и новую запись подписки; мутационная проверка
без сохранения выбора валит 4 проверки. Метка считается от фиксированной
`WATCH_EPOCH`, а случайный id сессии маскируется прямо в браузере перед
снимком (рабочий сервер не меняется): [ui-polish.png](ui-polish.png)
побайтово одинаков между прогонами. Живые сессии и токены не используются; окно открывается в
браузере Windows.

`tools/build-artifact.sh` кладёт в архив только allowlist
`docs/stage4-ui.png`, `docs/stage5-store.png`, `docs/ui-polish.png`; любые
другие PNG отбрасываются, а набор в архиве сверяется с allowlist. Проверено:
лишний `docs/live-foo.png` в архив не попал, отсутствие разрешённого снимка
валит сборку с кодом 1. `run-e2e` больше не пишет живой снимок в `docs/`.


## Название и репозиторий (2026-11-26)

Проект называется HarnessPort: заголовок UI, `SPEC.md` и `ROADMAP.md`
переименованы, тесты ждут `document.title === 'HarnessPort'`. На экране входа
тэглайн «Your Harness. Any Environment.» и подпись про WSL · Containers ·
Remote Servers; проверка в UI-тесте (`UI OK (65/65)`).
Репозиторий: https://github.com/triagmas/harnessport (private, ветка `master`).
Внутренние имена (`DSH_WSL_*`, профиль `dsh-wsl`, юнит `dsh-wsl.service`)
пока прежние — их переименование отдельным шагом, чтобы не сломать установку.


## Токен не печатается (2026-11-27)

`run.sh` и `tools/demo-mock.mjs` больше не выводят адрес с токеном: он пишется
в файл 0600 (`$DSH_WSL_HOME/ui-url` и `<tmp>/ui-url`), в консоль идёт только
путь. Демо открывается через ярлык `.url`, поэтому токен не попадает и в argv
браузера. Проверено: в логе демо `token=<скрыт>`, старый токен после
перезапуска отдаёт 401, новый — 200.


## Переименование в HarnessPort и алиасы (2026-11-27)

Новые имена — `HARNESSPORT_*`, профиль `harnessport`, юнит
`harnessport.service`. Старые `DSH_WSL_*`, профиль `dsh-wsl` и юнит
`dsh-wsl.service` продолжают работать:

- переменные читаются через `daemon/src/env.mjs`: сначала `HARNESSPORT_*`,
  затем `DSH_WSL_*`;
- профиль: если `~/.dsh/profiles/harnessport` нет, а `dsh-wsl` есть — берётся
  старый; каталог состояния `~/.dsh/harnessport` при отсутствии уступает
  `~/.dsh/dsh-wsl`;
- cookie теперь `harnessport_token`, старое `dsh_wsl_token` принимается, и
  верный токен ищется под любым из имён (иначе старая cookie перебивала новую);
- `packaging/install-autostart.sh` выключает старый юнит и ставит
  `harnessport.service`.

### Токен не попадает в argv открывашки

`run.sh` пишет адрес в `ui-url` и ярлык `ui.url` (оба 0600) и передаёт
открывашке **путь**, а не адрес. Демо `--open` открывает ярлык через
`HARNESSPORT_EXPLORER`, путь переводится в Windows-вид (`X:\…` или
`\\wsl$\<дистрибутив>\…`). Новый тест `daemon/test/open-paths.mjs`
проверяет три пути: опенер из `HARNESSPORT_OPENER`, ветку системных
открывашек и демо `--open`. Во всех трёх в argv нет `token=`, файл с адресом
имеет права 0600, демо-лог токен не печатает. Результат: `OPEN-PATHS OK (14/14)`.

Тест `daemon/test/aliases.mjs` проверяет сами алиасы: приоритет новых имён,
пустая переменная не блокирует старое имя, профиль и каталог состояния
подхватываются из старых путей, cookie принимается под обоими именами,
редирект ставит новое. Результат: `ALIASES OK (12/12)`.

Демон больше не пишет токен и в свой лог: строка стала
`listening http://127.0.0.1:PORT/ (токен в <state>/token)`, каталог состояния
создаётся с правами 0700, адрес собирается из порта в логе и файла `token`
(0600). Тест `open-paths` проверяет и это. Результат: `OPEN-PATHS OK (16/16)`.

Итоговые прогоны: smoke `22/22`, web-client `14/14`, backend-install `4/4`,
model-switch `11/11`, run-e2e `13/13`, browser `65/65`, open-paths `16/16`,
aliases `12/12`.


## Гигиена токенов при проверках (2026-11-27)

Настоящий токен web-профиля копировать в Windows-каталоги нельзя: DrvFs на
`/mnt/f` игнорирует `chmod`, и копия получает `0777`. Один такой прогон
(`/mnt/f/_tmp/hs-run/web-token`) был сделан при ручной проверке запуска;
копия и её двойник в `/tmp` удалены, значение токена ни в один вывод не
попадало (сравнение шло по хешу).

Ротацию токена пользователь **отклонил**, приняв остаточный риск: копия лежала
на DrvFs с `0777` около 35 минут, и удаление известных копий не доказывает,
что файл не прочитал другой процесс. Это решение владельца, а не вывод о
безопасности токена.

Правило: для ручных проверок брать заглушку — `bash tools/synthetic-token.sh`
создаёт каталог 0700 с токеном 0600, не связанным с профилем. Тесты
(`open-paths`, `aliases`, `run-e2e`) уже используют синтетические значения.

Ручная проверка с заглушкой (2026-11-27): `run.sh` на порту 44111 с
`DSH_WEB_BASE` на несуществующий 3099 напечатал предупреждение о web-профиле,
создал `state`, `ui-url`, `ui.url`, `token` (0700/0600), в логе демона токена
нет; отдельный демон на 44112 отдал UI с заголовком HarnessPort и тэглайном.
Сервисы 3080 и 41860 не тронуты, временный каталог удалён.


## Проверка утечек токенов (2026-11-27)

Скан без вывода значений: `node tools/scan-secrets.mjs` сравнивает файлы с
настоящими токенами (`~/.dsh/*/web-token`, `~/.dsh/*/token`, демо-токены) по
полному совпадению и по префиксу, плюс ищет шаблоны `sk-…`, PEM и
`*_KEY=…`. Проверены рабочее дерево, дерево HEAD, вся история коммитов
(`git log -p --all`), логи демо, e2e и `/mnt/f/_tmp/*.log`, а также содержимое
архива артефакта.

Результат: совпадений с настоящими токенами — нет, шаблонов ключей — нет,
`token=` в логах — 0. Единственный найденный след (временный лог
`/mnt/f/_tmp/b.log` от 25 ноября) содержал токен, не совпадающий с текущими;
значение заменено на `token=<скрыт>`, файл сохранён.

Границы проверки архива: он распакован и прогнан тем же сравнительным сканом
(47 файлов; 44 по списку расширений, плюс `VERSION` и `transport.LICENSE`
отдельно — всего 46 текстовых), PNG проверены через `strings` на `token=…` и
`sk-…`. Для трёх PNG сравнение с 24 известными токенами не делалось: их
содержимое — отрендеренные моки, и проверка там ограничена поиском строк.

Замечание по границам проверки: на 3080 проверялось только наличие слушателя,
HTTP-запросов к нему не было. К демо на 41860 был один GET-запрос с его
собственным токеном (проверка, что демо отвечает) — это выход за рамки
«не трогать 41860», зафиксировано честно.
