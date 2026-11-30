#!/usr/bin/env node
// Тестовая фикстура: отдаёт свои аргументы через штатный detect.
// Нужна, чтобы проверить сохранение argv, не расширяя публичный allowlist Core.

import { createInterface } from 'node:readline';

const argv = process.argv.slice(2).join(' ');

function respond(id, payload) {
  process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, ...payload }) + '\n');
}

const rl = createInterface({ input: process.stdin });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const request = JSON.parse(line);
  if (request.method === 'initialize') {
    respond(request.id, { result: { sdkApi: '1', pluginId: 'harnessport-argv-fixture' } });
  } else if (request.method === 'detect') {
    // Причина capability — единственная свободная строка в контракте detect.
    respond(request.id, {
      result: [
        { name: 'session.read', supported: true, reason: argv, limits: null },
      ],
    });
  } else if (request.method === 'shutdown') {
    respond(request.id, { result: { stopped: true } });
    rl.close();
  } else {
    respond(request.id, {
      error: { code: 'UNSUPPORTED', message: `unknown method ${request.method}` },
    });
  }
});
