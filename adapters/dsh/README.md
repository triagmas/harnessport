# harnessport-dsh — DSH Engine Adapter (R3)

Независимый адаптер DeepSeek Harness: line JSON-RPC по manifest v1, два
транспорта — SDK stdio (вендоренный `daemon/src/transport.mjs` + lifecycle
`dsh.mjs`) и Web mux (переиспользует `daemon/src/web.mjs`).

- Установки не ставит, нативный DSH не запускает при discovery.
- Только loopback web endpoint; токен читается из 0600-файла/env и не логируется.
- Неподдержанные операции — typed `UNSUPPORTED`, без имитации.
- Model switch не поддержан: модель фиксируется на initialize транспорта.
- `requestId` дедуплицирует prompt при reconnect.
- Транспорт выбирается явно: запрос неизвестного/недоступного транспорта и
  записанный discovery-транспорт, который больше не сконфигурирован, дают
  typed `UNSUPPORTED` без fallback. Недоступный SDK не считается
  сконфигурированным транспортом. Core принимает в discovery metadata только
  одиночный `web` и не публикует transport в `/v1/engines`.
- Контрактный тест `watch` использует только синтетический fixture
  (`HARNESSPORT_DSH_FOLLOW_FIXTURE`) с заведомо отсутствующим
  `HARNESSPORT_DSH_BIN` и пустым `HARNESSPORT_DSH_WEB_BASE`: события
  ограничены `max_events` и изолированы по `session_ref`. Без единого
  сконфигурированного транспорта `initialize` возвращает
  `{sdk:false, web:false}`, а `watchSession` — typed `UNSUPPORTED` без
  fallback на SDK.
- `HARNESSPORT_DSH_FIXTURE_*` и `HARNESSPORT_DSH_FOLLOW_FIXTURE` — только
  тестовые хуки (trace/launch, transport override, счётчик prompt). В
  production allowlist Core они не входят и отклоняются.

Запуск: `node index.mjs` (stdio). Конфиг: `HARNESSPORT_DSH_BIN`,
`HARNESSPORT_DSH_PROFILE`, `HARNESSPORT_DSH_CWD`, `HARNESSPORT_DSH_WEB_BASE`.

Windows: `HARNESSPORT_DSH_BIN` должен указывать на native `.exe` (или на `dsh`
из PATH). npm-шимы `.cmd`/`.bat` не поддержаны — адаптер возвращает typed
`UNSUPPORTED` до spawn, а не EINVAL/EFTYPE.
