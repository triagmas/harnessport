//! R8b remote adapter transport: relays R7 adapter RPCs over the connector
//! channel and enforces durable at-most-once dispatch identity in Core.

use crate::api::WatchBinding;
use crate::events::now_rfc3339;
use crate::grants::GrantScope;
use crate::remote::{
    DispatchClaim, DispatchRecord, R8bManager, RemoteAdapterBinding, RemoteHostConfig,
    sanitize_error,
};
use harnessport_adapter_host::AdapterTransport;
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::SessionRef;
use harnessport_protocol::ipc::RequestScope;
use harnessport_protocol::remote::RemoteError;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// Methods relayed read/write through `adapter.rpc` (sendMessage uses dispatch).
const RELAY_METHODS: [&str; 8] = [
    "detect",
    "getCapabilities",
    "listSessions",
    "getHistory",
    "attachSession",
    "pollAttachment",
    "detachAttachment",
    "watchSession",
];

/// Adapter transport for one allowlisted remote adapter.
pub struct RemoteAdapterTransport {
    manager: Arc<R8bManager>,
    host: RemoteHostConfig,
    binding: RemoteAdapterBinding,
    /// Config generation captured when this transport was opened. Any later
    /// operator config replacement invalidates the transport.
    generation: u64,
    opened: bool,
}

impl RemoteAdapterTransport {
    pub fn new(
        manager: Arc<R8bManager>,
        host: RemoteHostConfig,
        binding: RemoteAdapterBinding,
    ) -> Self {
        let generation = manager.config_generation();
        Self::new_at_generation(manager, host, binding, generation)
    }

    /// Builds a transport whose host/binding were read under the exact config
    /// generation snapshot, so a config swap cannot combine new generation
    /// with a stale host/binding pair.
    pub(crate) fn new_at_generation(
        manager: Arc<R8bManager>,
        host: RemoteHostConfig,
        binding: RemoteAdapterBinding,
        generation: u64,
    ) -> Self {
        Self {
            manager,
            host,
            binding,
            generation,
            opened: false,
        }
    }

    fn ensure_current_generation(&self) -> Result<(), PortError> {
        if self.manager.config_generation() != self.generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась: transport устарел",
            ));
        }
        Ok(())
    }

    /// Stable dispatch identity: host/env/installation/engine/session + request.
    fn dispatch_id(scope: &RequestScope, request_id: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"r8b-dispatch\0");
        hasher.update(scope.environment_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(scope.installation_id.as_deref().unwrap_or("").as_bytes());
        hasher.update(b"\0");
        let (engine, session_key) = scope
            .session_ref
            .as_ref()
            .map(|session| {
                (
                    session.installation.engine_id.clone(),
                    session.identity_key(),
                )
            })
            .unwrap_or_default();
        hasher.update(engine.as_bytes());
        hasher.update(b"\0");
        hasher.update(session_key.as_bytes());
        hasher.update(b"\0");
        hasher.update(request_id.as_bytes());
        hex(&hasher.finalize())
    }

    fn fingerprint(method: &str, params: &Value, scope: &RequestScope) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"r8b-fingerprint\0");
        hasher.update(method.as_bytes());
        hasher.update(b"\0");
        hasher.update(params.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(serde_json::to_string(scope).unwrap_or_default().as_bytes());
        hex(&hasher.finalize())
    }

    async fn dispatch(&mut self, params: Value, scope: RequestScope) -> Result<Value, PortError> {
        self.ensure_current_generation()?;
        let request_id = params
            .get("requestId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| PortError::invalid_input("dispatch без requestId"))?
            .to_string();
        if scope.request_id.as_deref() != Some(request_id.as_str()) {
            return Err(PortError::invalid_input(
                "dispatch scope.request_id не совпадает с payload",
            ));
        }
        let session: SessionRef = params
            .get("sessionRef")
            .cloned()
            .ok_or_else(|| PortError::invalid_input("dispatch без sessionRef"))
            .and_then(|value| {
                serde_json::from_value(value)
                    .map_err(|error| PortError::invalid_input(format!("sessionRef: {error}")))
            })?;
        session
            .validate()
            .map_err(|error| PortError::invalid_input(error.to_string()))?;
        let scope_session = scope
            .session_ref
            .as_ref()
            .ok_or_else(|| PortError::invalid_input("dispatch scope без session_ref"))?;
        if scope_session.identity_key() != session.identity_key() {
            return Err(PortError::permission_required(
                "dispatch scope sessionRef не совпадает с payload",
            ));
        }
        let environment = &self.host.environment_id;
        if &session.installation.environment_id != environment
            || session.installation.engine_id != self.binding.engine_id
            || session.installation.installation_id != self.binding.installation_id
        {
            return Err(PortError::permission_required(
                "dispatch sessionRef чужой environment/installation/engine",
            ));
        }
        // R8b operator grant must still be live at dispatch time and belong to
        // the exact config generation this transport was opened under.
        let config = self.manager.config_snapshot();
        if config.generation != self.generation {
            return Err(PortError::permission_required(
                "R8b конфигурация изменилась: transport устарел",
            ));
        }
        let now = std::time::SystemTime::now();
        let grant_scope = GrantScope {
            environment_id: environment.clone(),
            installation_id: Some(self.binding.installation_id.clone()),
            engine_id: Some(self.binding.engine_id.clone()),
            session_ref: Some(session.clone()),
            task_id: scope.task_id.clone(),
        };
        if config
            .grants
            .expiry_for("session.send", &grant_scope, now)
            .is_none()
        {
            return Err(PortError::permission_required(
                "нет действующего R8b grant session.send для dispatch",
            ));
        }
        let dispatch_id = Self::dispatch_id(&scope, &request_id);
        let fingerprint = Self::fingerprint("sendMessage", &params, &scope);
        let now_text = now_rfc3339();
        let claim = self.manager.claim_dispatch(
            DispatchRecord {
                dispatch_id: dispatch_id.clone(),
                fingerprint: fingerprint.clone(),
                host_id: self.host.id.clone(),
                adapter_id: self.binding.adapter_id.clone(),
                environment_id: environment.as_str().to_string(),
                installation_id: self.binding.installation_id.clone(),
                engine_id: self.binding.engine_id.clone(),
                session_key: session.identity_key(),
                request_id: request_id.clone(),
                status: "dispatching".to_string(),
                result: None,
                error: None,
                grant_scope: Some(grant_scope.clone()),
                created_at: now_text.clone(),
                updated_at: now_text,
            },
            self.generation,
            &grant_scope,
        )?;
        match claim {
            DispatchClaim::Claimed => {}
            DispatchClaim::Conflict => {
                return Err(PortError::new(
                    ErrorCode::Conflict,
                    "dispatch_id уже использован с другим payload fingerprint",
                ));
            }
            DispatchClaim::Duplicate(existing) => {
                if existing.fingerprint != fingerprint {
                    return Err(PortError::new(
                        ErrorCode::Conflict,
                        "dispatch_id уже использован с другим payload fingerprint",
                    ));
                }
                match existing.status.as_str() {
                    "completed" => {
                        return existing.result.ok_or_else(|| {
                            PortError::new(
                                ErrorCode::NotVerified,
                                "dispatch помечен completed без сохранённого результата",
                            )
                        });
                    }
                    "failed" => {
                        return Err(match existing.error {
                            Some(error) => PortError::new(error.code, error.message),
                            None => PortError::new(
                                ErrorCode::EngineError,
                                "remote dispatch ранее завершился ошибкой",
                            ),
                        });
                    }
                    "dispatching" | "unknown" => {
                        // Outcome is ambiguous: never resend blindly. Return the
                        // connector's deduplicated/outcome_unknown contract.
                        return Ok(json!({
                            "accepted": false,
                            "deduplicated": true,
                            "duplicate": true,
                            "status": "outcome_unknown",
                            "requestId": request_id,
                        }));
                    }
                    _ => {
                        return Err(PortError::new(
                            ErrorCode::NotVerified,
                            "неизвестный статус durable dispatch record",
                        ));
                    }
                }
            }
        }
        let manager = Arc::clone(&self.manager);
        let host_id = self.host.id.clone();
        let adapter_id = self.binding.adapter_id.clone();
        let generation = self.generation;
        let dispatch_id_owned = dispatch_id.clone();
        let fingerprint_owned = fingerprint.clone();
        let grant_scope_owned = grant_scope.clone();
        // После durable claim отправка/терминализация принадлежат отдельной
        // задаче, а не HTTP-handler: обрыв клиента не должен оставлять запись
        // навсегда в dispatching и не должен отменять фиксацию unknown.
        let operation = tokio::spawn(async move {
            #[cfg(test)]
            manager
                .test_barrier_pass(crate::remote::TestBarrierStage::BeforeDispatchRpc)
                .await;
            let call = manager
                .guarded_dispatch_call(
                    &host_id,
                    generation,
                    "adapter.dispatch",
                    json!({
                        "adapter_id": adapter_id,
                        "dispatch_id": dispatch_id_owned,
                        "fingerprint": fingerprint_owned,
                        "params": params,
                    }),
                    Some(scope),
                    &grant_scope_owned,
                )
                .await;
            match call {
                Ok(value) => {
                    let status = if value.get("duplicate").and_then(Value::as_bool) == Some(true)
                        || value.get("status").and_then(Value::as_str) == Some("outcome_unknown")
                    {
                        "unknown"
                    } else {
                        "completed"
                    };
                    // The terminal save re-checks generation and grant expiry
                    // atomically. Any failure leaves the record unknown without a
                    // result and is surfaced as an error, never as success.
                    manager.update_dispatch_authorized(
                        &dispatch_id_owned,
                        status,
                        Some(value.clone()),
                        None,
                        generation,
                        &grant_scope,
                    )?;
                    Ok(value)
                }
                Err(error) => {
                    // Once the durable claim exists, any failure is ambiguous:
                    // record unknown and never resend or report a terminal result.
                    let record = RemoteError {
                        code: error.code,
                        message: sanitize_error(error.code),
                    };
                    let _ =
                        manager.update_dispatch(&dispatch_id_owned, "unknown", None, Some(record));
                    Err(error)
                }
            }
        });
        match operation.await {
            Ok(result) => result,
            Err(_) => {
                let record = RemoteError {
                    code: ErrorCode::EngineError,
                    message: sanitize_error(ErrorCode::EngineError),
                };
                let _ = self
                    .manager
                    .update_dispatch(&dispatch_id, "unknown", None, Some(record));
                Err(PortError::new(
                    ErrorCode::EngineError,
                    "remote dispatch operation завершилась без результата",
                ))
            }
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[async_trait::async_trait]
impl AdapterTransport for RemoteAdapterTransport {
    async fn call_scoped(
        &mut self,
        method: &str,
        params: Value,
        scope: Option<RequestScope>,
    ) -> Result<Value, PortError> {
        self.ensure_current_generation()?;
        match method {
            "initialize" => {
                self.manager.ensure_online(&self.host.id)?;
                if !self.opened {
                    let value = self
                        .manager
                        .guarded_call(
                            &self.host.id,
                            self.generation,
                            "adapter.open",
                            json!({"adapter_id": self.binding.adapter_id}),
                            None,
                        )
                        .await?;
                    if value.get("engine_id").and_then(Value::as_str)
                        != Some(self.binding.engine_id.as_str())
                    {
                        return Err(PortError::new(
                            ErrorCode::IdentityMismatch,
                            "remote adapter engine_id не совпал с binding",
                        ));
                    }
                    self.opened = true;
                }
                Ok(json!({"sdkApi": harnessport_protocol::ipc::SDK_API_VERSION}))
            }
            "sendMessage" => {
                let scope = scope.ok_or_else(|| {
                    PortError::invalid_input("sendMessage требует scoped RequestScope")
                })?;
                self.manager.ensure_online(&self.host.id)?;
                self.dispatch(params, scope).await
            }
            method if RELAY_METHODS.contains(&method) => {
                self.manager.ensure_online(&self.host.id)?;
                if let Some(scope) = &scope {
                    if scope.environment_id != self.host.environment_id {
                        return Err(PortError::permission_required(
                            "adapter scope environment не совпадает с host",
                        ));
                    }
                }
                self.manager
                    .guarded_call(
                        &self.host.id,
                        self.generation,
                        "adapter.rpc",
                        json!({
                            "adapter_id": self.binding.adapter_id,
                            "method": method,
                            "params": params,
                        }),
                        scope,
                    )
                    .await
            }
            other => Err(PortError::unsupported(format!(
                "метод {other} не входит в R8b adapter allowlist"
            ))),
        }
    }

    async fn stop(&mut self) {
        if self.opened {
            if self.ensure_current_generation().is_ok() {
                let _ = self
                    .manager
                    .guarded_call(
                        &self.host.id,
                        self.generation,
                        "adapter.close",
                        json!({"adapter_id": self.binding.adapter_id}),
                        None,
                    )
                    .await;
            }
            self.opened = false;
        }
    }
}

impl RemoteAdapterBinding {
    /// Builds the R7 binding shape for the remote synthetic manifest.
    pub fn r7_binding(&self) -> WatchBinding {
        self.watch_binding.clone()
    }
}
