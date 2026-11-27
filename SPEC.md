# HarnessPort — спецификация

## 1. Что делаем

Свой интерфейс над DeepSeek Harness, работающим в WSL. Три независимых слоя,
каждый обновляется отдельно:

    фронтенд  ──WS──▶  демон-шлюз  ──stdio JSON-RPC──▶  DSH в профиле harnessport

DSH не патчится. Фронтенд не знает про DSH. Демон — единственный, кто знает оба.

## 2. Границы

Входит (статус на 2026-11-24):
- вход в аккаунт провайдера, показ лимитов (5 часов / неделя / месяц) —
  **не сделано**: в DSH 0.2.2-rc.3 нет API таких окон. Аккаунт даёт OAuth-грант,
  профиль, баланс кошелька и уведомления; usage — веб-страница
  platform.deepseek.com/usage, не RPC. Токен Chat Completions лимитов не даёт;
- выбор модели во фронтенде, передача ровно одного id дальше — сделано;
- собственный магазин плагинов фронтенда — сделано;
- каталог backend-плагинов DSH (host-часть) — сделано (генератор + UI).

Не входит:
- правка установки DSH и его node_modules
- DSH client-плагины в своём UI (см. §9)
- многопользовательский режим, удалённый доступ

## 3. Проверенные факты

Установка: ~/.local/lib/node_modules/@deepseek-ai/dsh, версия 0.2.2-rc.3
Node: v22.23.5, pnpm 10.34.9
Профили: ~/.dsh/profiles/<имя>  (есть web, headless, harnessport; прежнее имя dsh-wsl работает как алиас)

Шаблоны профилей (из dsh-official-bundles, PROFILE_TEMPLATES):
  acp          = [dsh-base, dsh-acp-app]
  web          = [dsh-base, dsh-web-app]
  headless     = [dsh-base, dsh-headless]
  sdk          = [dsh-base, dsh-sdk-app]
  sdk-minimal  = [dsh-sdk-minimal]

Создание своего профиля из шаблона (не штатного имени):
  dsh --profile harnessport --from-default-profile sdk
Установка в имя штатного профиля с --from-default-profile отклоняется.

SDK wire protocol (dsh-sdk-protocol, newline-delimited JSON-RPC 2.0 по stdio):
  клиент → сервер: initialize, session/prompt, session/query, session/resume,
                   session/wait, session/working-directory/get,
                   session/working-directory/set, shutdown
  сервер → клиент: approval/request, user-question/ask, user-question.cancelled,
                   session.event, session.status, session.query.completed,
                   subagent.started, subagent.finished

InitializeParams: cwd, provider, model, reasoningEffort?, maxTokens?,
                  approvalRequests?, capabilities.userQuestions?

Транспорт: JsonRpcLineTransport вендорен как JS в daemon/src/transport.mjs
(MIT, transport.LICENSE), VENDORED_FROM = 0.2.2-rc.3. При старте демон сверяет
`dsh --version` с этой константой; несовпадение → FATAL и exit 1.

ВНИМАНИЕ: npm-версия @deepseek-ai/dsh-sdk-protocol = 0.0.1-rc.1,
установленная = 0.2.2-rc.3. Ставить из npm нельзя — типы разойдутся с рантаймом.

Модель должна быть объявлена в конфиге профиля. Иначе pi-ai бросает
UNKNOWN_MODEL на resolveCallConfig; демон показывает это явным кодом
`UNKNOWN_MODEL` (текст pi-ai: «has no configured model»).

Роль инструкции (pi-ai, openai-completions):
  instructionRole = model.reasoning && compat.supportsDeveloperRole
                    ? "developer" : "system"
  detectCompat для незнакомого baseURL даёт supportsDeveloperRole = true.
  reasoning наследуется из base?.reasoning при совпадении с каталожной записью;
  без каталожного совпадения и без reasoningEfforts — false.
  Наблюдённая роль в перехваченном теле — system.

Гейтвей: на запуск генерируется секрет, ребёнку уходит через HARNESSPORT_GW_KEY (и старое DSH_WSL_GW_KEY);
POST /v1/chat/completions принимает только точный `Bearer <секрет>`, иначе 401
и апстрим не вызывается. Клиентский Authorization не пробрасывается.

Сессия: демон переиспользует sessionId между WS-подключениями; reload UI
не создаёт новую сессию. Pending approval переживает замену сокета: демон
переносит его до destroy, UI склеивает повтор по approvalId.

Замеры плагинов (scope @deepseek-ai установки): 91 пакет с dsh.client,
20 с dsh.bundle.patch без dsh.client. По всему дереву ранее: 246 без client,
22 с bundle, из них 2 с client.

Лимиты: в dsh-deepseek-account 0.2.2-rc.3 API окон 5ч/нед/мес отсутствует.
Доступны getState (status + links.usageUrl), getProfile, getBalance
(кошельки recharge/bonus), getNotifications; usage — внешняя страница
platform.deepseek.com/usage. Это Host-сервис для web UI; SDK-профиль его RPC
не отдаёт, поэтому демон не может запросить баланс через текущий контракт.

headless --json (для справки, не используем как основу):
  флаги: --json, --session-id, --permission-mode, --approval-policy, --add-dir
  события: session, status(turn_start/step_start/step_end/turn_end), thinking,
           text, tool_call, tool_result, final, error
  лимиты: строка события 8 КиБ, строка целиком 32 КиБ, final без лимита
  ОГРАНИЧЕНИЕ: одна задача за запуск, без интерактивного продолжения,
               живого канала approval нет.

## 4. Гипотезы — итог

| Гипотеза | Результат | Доказательство |
|---|---|---|
| профиль harnessport поднимается и отвечает на initialize | да | docs/verified.md, этап 0 |
| handshake с фиктивным apiKeyEnv проходит | да | этап 0, initialize + prompt |
| models: [{id}] принимается без name/contextWindow | да | этап 1, dump-config |
| реальное тело совпадает со статическим разбором | да | перехват 52 305 байт |
| мёртвая client-половина не мешает host-части | **не проверена** | фильтр `dsh.client` исключает смешанные пакеты; загрузка host-части без client не тестировалась |

Гипотеза о смешанных пакетах остаётся открытой: этап 5 проверял только
отбор backend-only пакетов (у которых `dsh.client` нет вовсе).

## 5. Аутентификация

Реализовано в daemon/src/server.mjs:

1. демон слушает 127.0.0.1 явно (listen(port, "127.0.0.1"))
2. при старте генерирует токен, пишет в файл 0600
3. печатает URL с ?token=... (открытие браузера — вручную)
4. GET / с верным токеном → HttpOnly SameSite=Strict cookie → 302 на чистый URL
5. WebSocket аутентифицируется cookie; Origin сверяется целиком, не по префиксу;
   sec-fetch-site: cross-site отклоняется
6. только после успешной аутентификации демон спавнит dsh --profile harnessport

Почему cookie, а не заголовок: браузерный WebSocket API не позволяет задать
произвольный заголовок при рукопожатии.

Права агента по умолчанию workspace-write. Расширение — только через
approval/request, который пользователь видит в интерфейсе.

Никогда: bind на IP WSL как обход localhostForwarding; токен в query для WS.

## 6. Контракты

### 6.1 демон ↔ DSH
stdio, newline-delimited JSON-RPC 2.0. Демон — клиент, DSH — сервер.
Спавн: dsh --profile harnessport
Потоки: child.stdin ← запросы, child.stdout → ответы и уведомления.
stdout DSH принадлежит только JSON-RPC (sdk-app это гарантирует).

### 6.2 демон ↔ фронтенд
WebSocket, свой формат. Реализовано:
  up:   prompt {text}, answer {approvalId, outcome}, model {model}, cancel
  down: session {sessionId}, ready {pid, model, models}, limits {fiveHour, week,
        month, account}, text, thinking, tool_call, tool_result,
        approval_request, status, error, final
Маппинг session.event → down-события живёт в демоне:
  assistant/message → text, thinking; tool/call → tool_call;
  tool/result → tool_result; turn/end → final; session.status → status.

### 6.3 демон ↔ апстрим (только тестовый маршрут)
Реальный маршрут: DSH сам ходит к провайдеру `cliproxy` (proxy.zdeo.ru) с
ключом `CLIPROXY_API_KEY` из окружения; демон в этом пути не участвует.

Тестовый маршрут: DSH ходит в демон (provider `dsh-wsl-gw`), демон — тонкий
прокси к OpenAI Chat Completions:
  POST /v1/chat/completions — принять, подставить ключ, пробросить SSE.
  Путь /v1 у апстрима уже есть, поэтому у входящего он срезается.
GET /v1/models НЕ реализуем: список моделей остаётся во фронтенде.
Ключ апстрима задаётся только локально: HARNESSPORT_UPSTREAM_KEY или файл
STATE/upstream.key с правами 0600 (иначе FATAL и exit 1). В чат, argv и
репозиторий ключ не попадает.
Проверено на моке; реальный вызов CLIProxy не проверен (ключа нет в окружении
теста).

## 7. Конфиг DSH

В ~/.dsh/profiles/harnessport/cordis.patch.yml (копия profiles/harnessport.patch.yml):

- id: llm-pi-ai
  config:
    providers:
      cliproxy:                        # реальный маршрут, тот же, что в профиле web
        api: openai-completions
        baseURL: https://proxy.zdeo.ru/v1
        apiKeyEnv: CLIPROXY_API_KEY    # ключ из окружения, в чат не попадает
        models: [gpt-6.2-sol]
      dsh-wsl-gw:                      # только тесты: мок апстрима на демоне
        api: openai-completions
        baseURL: http://127.0.0.1:41800/v1
        apiKeyEnv: HARNESSPORT_GW_KEY
        models: [dsh-wsl-test]

По умолчанию демон поднимает provider cliproxy, model gpt-6.2-sol; тесты
переопределяют HARNESSPORT_PROVIDER=dsh-wsl-gw и HARNESSPORT_MODEL=dsh-wsl-test.

Аккаунт DeepSeek (provider deepseek-account) проверен отдельным прогоном:
initialize и listing моделей проходят, но запрос получает
`402 Insufficient Balance` (`ACCOUNT_QUOTA`). Поэтому реальный маршрут —
CLIProxy, а не публичный аккаунт.

Если гейтвей требует system, но нужны уровни reasoning — ставить
compat.supportsDeveloperRole: false, а не отказываться от reasoningEfforts.

## 8. §8 решён: вариант A

Решение (2026-11-23): статический список моделей в cordis.patch.yml.
Демон не пишет в профиль DSH. Список для UI приходит из демона
(HARNESSPORT_MODELS, по умолчанию gpt-6.2-sol) и обязан совпадать с профилем;
дублирование осознанное. Смена модели перезапускает dsh (initialize привязан
к модели на процесс), история при этом не переносится.

## 9. Плагины: два независимых магазина

### Backend-каталог (DSH)
Формат: index.json (format 1) + icons/, поля title, plugins[].name,
plugins[].versions[] {version, source}, engines.dsh/node.

В формате НЕТ поля client/host. Фильтр делает издатель индекса.
Работающий механизм фильтра в UI — metadata.category и metadata.labels.

Критерий отбора (реализован в tools/catalog.mjs):
  1. есть dsh.bundle.patch
  2. нет dsh.client
  3. metadata.category = backend, labels = [no-ui]
  4. engines.dsh и engines.node переносятся в индекс

Замеры по установленному DSH: 91 пакет объявляет dsh.client, 20 — backend
(bundle без client) в scope @deepseek-ai. Генератор проверен на фикстурах
и на реальной установке: в индекс попадают ровно 20.

Установка: dsh plugin --profile dsh-wsl add <пакет> (вручную; UI показывает
команду, автоматизация — не сделана).

Проверено только отбор backend-only пакетов. Загрузка host-части смешанного
пакета (с `dsh.client`) без client-половины не проверялась: такие пакеты
фильтр исключает, и в тестах они не участвуют.

### Frontend-каталог (свой)
Свой формат: frontend/plugins/<id>/manifest.json
  {id, name, version, description, compat.frontend, entry}
Свой загрузчик в frontend/app.js: dynamic import, activate({mount}),
установка в localStorage, снятие удаляет mount. Совместимость — по
compat.frontend (^1.x). С DSH не связан ничем. Демо: hello.

### Что проверено про конкретные плагины
@mars-sea/dsh-commandcode-provider 0.19.0: dsh.bundle есть, dsh.client есть,
  engines.node >=24.9 (наш 22.23.5 — не подходит), client требует react,
  jsx-runtime, dsh-client-ui-primitives; RPC: remote.commandcode, credentials,
  settings, prices, analytics, report
dsh-opencode-go 0.4.7: dsh.bundle есть, dsh.client есть, engines.node
  ^22.19.0 || >=24.0.0 (подходит); client требует react, jsx-runtime,
  dsh-client-ui-primitives, dsh-client-store; RPC: remote.opencodeGoModels,
  opencodeGoUsage, opencodeGoAccounts, opencodeGoAnalytics, credentials

Вывод: клиенты обоих зависят от RPC хоста, но это не доказывает
неработоспособность клиента целиком. В нашей схеме client-половины не нужны.

## 10. Открытые решения

1. Лимиты 5ч/нед/мес: API в DSH нет. Максимум — баланс кошелька через
   OAuth-грант dsh-deepseek-account, но SDK-профиль этот RPC не отдаёт;
   альтернатива — только ссылка на platform.deepseek.com/usage.
2. Автоматизация установки backend-плагина из UI (сейчас команда dsh plugin).
3. Перенос истории при смене модели (сейчас dsh перезапускается).
4. Хранение токена реального аккаунта — файл 0600 или системный keyring.
