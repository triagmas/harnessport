#!/usr/bin/env node
// Независимый mock-адаптер на Node.js: доказывает, что IPC-контракт не привязан
// к Rust. Реализует те же методы, что Rust-мок, и проверяет jsonrpc/scope.

import { createInterface } from 'node:readline';

const SDK_API = '1';
const SESSION_SEND_SUPPORTED = false;
let sendCount = 0;

function respond(id, payload) {
  process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, ...payload }) + '\n');
}

function error(id, code, message) {
  return respond(id, { error: { code, message } });
}

function capabilities() {
  return [
    { name: 'session.read', supported: true, reason: null, limits: null },
    { name: 'history.read', supported: true, reason: null, limits: { schema: 'harnessport.history.v1' } },
    { name: 'session.watch', supported: true, reason: null, limits: null },
    {
      name: 'session.send',
      supported: SESSION_SEND_SUPPORTED,
      reason: 'mock adapter is read-only',
      limits: null,
    },
  ];
}

function sessionRef(environmentId) {
  return {
    installation: {
      environment_id: environmentId,
      engine_id: 'node-mock',
      installation_id: 'node-mock-install',
    },
    native_session_id: 'node-session-1',
    project_id: null,
  };
}

function handle(request) {
  const { id, method, params, scope } = request;
  if (request.jsonrpc !== '2.0') {
    return error(id, 'INCOMPATIBLE_VERSION', 'jsonrpc must be 2.0');
  }
  const environmentId =
    scope?.environment_id ?? params?.environmentId ?? 'env-unknown';
  switch (method) {
    case 'initialize':
      return respond(id, { result: { sdkApi: SDK_API, pluginId: 'harnessport-node-mock' } });
    case 'detect':
      return respond(id, { result: capabilities() });
    case 'listSessions':
      return respond(id, { result: { sessions: [sessionRef(environmentId)] } });
    case 'getHistory':
      return respond(id, {
        result: {
          schema: 'harnessport.history.v1',
          session_ref: params?.sessionRef ?? sessionRef(environmentId),
          source: 'node-mock',
          messages: [
            {
              id: 'node-message-1',
              role: 'user',
              blocks: [{ type: 'text', text: 'node mock message' }],
            },
          ],
        },
      });
    case 'getCapabilities':
      return respond(id, { result: capabilities() });
    case 'sendMessage': {
      if (SESSION_SEND_SUPPORTED !== true) {
        return error(id, 'UNSUPPORTED', 'session.send не поддержан node-моком');
      }
      if (!scope || !scope.environment_id) {
        return error(id, 'ENGINE_ERROR', 'sendMessage требует scope.environment_id');
      }
      sendCount += 1;
      return respond(id, {
        result: { accepted: true, requestId: params?.requestId ?? null, sendCount },
      });
    }
    case 'sendCount':
      return respond(id, { result: sendCount });
    case 'shutdown':
      return respond(id, { result: { stopped: true } });
    default:
      return error(id, 'UNSUPPORTED', `неизвестный метод ${method}`);
  }
}

const rl = createInterface({ input: process.stdin });
let shuttingDown = false;
rl.on('line', (line) => {
  if (shuttingDown || !line.trim()) return;
  let request;
  try {
    request = JSON.parse(line);
  } catch {
    error(0, 'ENGINE_ERROR', 'malformed JSON');
    return;
  }
  handle(request);
  if (request.method === 'shutdown') {
    shuttingDown = true;
    rl.close();
  }
});
