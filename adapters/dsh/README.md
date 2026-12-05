# harnessport-dsh — DSH Engine Adapter (R3)

Независимый адаптер DeepSeek Harness: line JSON-RPC по manifest v1, два
транспорта — SDK stdio (вендоренный `daemon/src/transport.mjs` + lifecycle
`dsh.mjs`) и Web mux (переиспользует `daemon/src/web.mjs`).

- Установки не ставит, нативный DSH не запускает при discovery.
- Только loopback web endpoint; токен читается из 0600-файла/env и не логируется.
- Неподдержанные операции — typed `UNSUPPORTED`, без имитации.
- Model switch не поддержан: модель фиксируется на initialize транспорта.
- `requestId` дедуплицирует prompt при reconnect.

Запуск: `node index.mjs` (stdio). Конфиг: `HARNESSPORT_DSH_BIN`,
`HARNESSPORT_DSH_PROFILE`, `HARNESSPORT_DSH_CWD`, `HARNESSPORT_DSH_WEB_BASE`.

Windows: `HARNESSPORT_DSH_BIN` должен указывать на native `.exe` (или на `dsh`
из PATH). npm-шимы `.cmd`/`.bat` не поддержаны — адаптер возвращает typed
`UNSUPPORTED` до spawn, а не EINVAL/EFTYPE.
