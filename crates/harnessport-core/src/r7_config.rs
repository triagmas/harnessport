//! Strict operator-owned R7 configuration (`--r7-config`).
//!
//! Конфиг оператора — доверенная граница: неизвестные поля, неверные типы,
//! неизвестные permissions и env-ключи отклоняются до запуска адаптеров и
//! до мутации состояния Core. Fixture/test env не входят в allowlist и не
//! передаются production-адаптерам.
//!
//! Отсутствующий `binding.manifest` (обычный путь, `NotFound`) не превращает
//! весь конфиг в ошибку: binding сохраняется, а на discovery установка
//! становится `unavailable` без запуска процесса. Существующий манифест
//! читается строго (неизвестные поля, битый JSON, не-EngineAdapter, чужой
//! `engine` или неизвестные permissions отклоняются сразу); тот же строгий
//! манифест повторно проверяется непосредственно перед spawn адаптера.
//! Необычный тип (каталог, symlink) отклоняется сразу.

use crate::api::WatchBinding;
use crate::grants::{Grant, GrantScope, GrantStore};
use harnessport_protocol::errors::{ErrorCode, PortError};
use harnessport_protocol::identity::{EnvironmentDescriptor, EnvironmentId};
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Разрешённые permissions для R7 operator grants.
pub const R7_OPERATOR_PERMISSIONS: [&str; 10] = [
    "session.read",
    "history.read",
    "session.send",
    "session.watch",
    "session.attach",
    "task.read",
    "task.cancel",
    "tool.observe",
    "tool.provide",
    "tool.approve",
];

const DSH_ENV: [&str; 6] = [
    "HARNESSPORT_DSH_BIN",
    "HARNESSPORT_DSH_PROFILE",
    "HARNESSPORT_DSH_CWD",
    "HARNESSPORT_DSH_WEB_BASE",
    "DSH_WEB_TOKEN_FILE",
    "HARNESSPORT_GW_KEY",
];
const PI_ENV: [&str; 4] = [
    "HARNESSPORT_PI_SESSIONS",
    "HARNESSPORT_PI_ENVIRONMENT",
    "HARNESSPORT_PI_INSTALLATION",
    "HARNESSPORT_PI_SDK",
];
const OPENCODE_ENV: [&str; 6] = [
    "HARNESSPORT_OPENCODE_ENVIRONMENT",
    "HARNESSPORT_OPENCODE_INSTALLATION",
    "HARNESSPORT_OPENCODE_ENDPOINT",
    "HARNESSPORT_OPENCODE_AUTH",
    "HARNESSPORT_OPENCODE_DATA",
    "HARNESSPORT_OPENCODE_CLI_PATHS",
];
const CODEX_ENV: [&str; 3] = [
    "HARNESSPORT_CODEX_SESSIONS",
    "HARNESSPORT_CODEX_ENVIRONMENT",
    "HARNESSPORT_CODEX_INSTALLATION",
];

/// Allowlist env-переменных для конкретного движка. `None` — движок не имеет
/// разрешённых env; любая попытка передать env отклоняется.
pub fn allowed_env_for_engine(engine_id: &str) -> Option<&'static [&'static str]> {
    match engine_id {
        "dsh" => Some(&DSH_ENV),
        "pi" => Some(&PI_ENV),
        "opencode" => Some(&OPENCODE_ENV),
        "codex" => Some(&CODEX_ENV),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct BindingEnv {
    pub binding: WatchBinding,
    pub env: BTreeMap<String, String>,
}

/// Результат строгого разбора operator-конфига.
#[derive(Debug)]
pub struct LoadedR7Config {
    pub bindings: Vec<WatchBinding>,
    pub binding_envs: Vec<BindingEnv>,
    pub environments: Vec<EnvironmentDescriptor>,
    pub grants: GrantStore,
    pub mcp_server: Option<PathBuf>,
    pub fixture_approvals: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct R7ConfigFile {
    #[serde(default)]
    bindings: Vec<BindingFile>,
    #[serde(default)]
    environments: Vec<EnvironmentFile>,
    #[serde(default)]
    grants: Vec<GrantFile>,
    #[serde(default)]
    mcp_server: Option<PathBuf>,
    #[serde(default)]
    fixture_approvals: bool,
}

/// Строгая запись окружения: `deny_unknown_fields` не наследуется от
/// `EnvironmentDescriptor`, поэтому разбираем через отдельную структуру.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvironmentFile {
    id: EnvironmentId,
    host_os: harnessport_protocol::identity::HostOs,
    kind: harnessport_protocol::identity::EnvironmentKind,
    locator: String,
    state: harnessport_protocol::identity::EnvironmentState,
}

impl EnvironmentFile {
    fn into_descriptor(self) -> EnvironmentDescriptor {
        EnvironmentDescriptor {
            id: self.id,
            host_os: self.host_os,
            kind: self.kind,
            locator: self.locator,
            state: self.state,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingFile {
    manifest: PathBuf,
    environment_id: String,
    installation_id: String,
    engine_id: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantFile {
    id: String,
    permission: String,
    expires_at_unix_ms: u64,
    scope: GrantScope,
}

/// Загружает и валидирует operator-конфиг R7. Любая ошибка формата/безопасности
/// остаётся fail-closed до запуска процессов и до мутации state: вызывающий
/// (daemon) обязан вызвать эту функцию до `CoreState::new`.
pub fn load_r7_config_file(path: &std::path::Path) -> Result<LoadedR7Config, PortError> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|error| PortError::new(ErrorCode::EngineError, format!("--r7-config: {error}")))?;
    if !meta.file_type().is_file() {
        return Err(PortError::invalid_input(
            "--r7-config должен быть обычным файлом",
        ));
    }
    let bytes = std::fs::read(path).map_err(|error| {
        PortError::new(
            ErrorCode::EngineError,
            format!("--r7-config чтение: {error}"),
        )
    })?;
    let file: R7ConfigFile = serde_json::from_slice(&bytes)
        .map_err(|error| PortError::invalid_input(format!("--r7-config JSON: {error}")))?;
    build_config(file)
}

fn build_config(file: R7ConfigFile) -> Result<LoadedR7Config, PortError> {
    let environments: Vec<EnvironmentDescriptor> = file
        .environments
        .into_iter()
        .map(EnvironmentFile::into_descriptor)
        .collect();
    let mut environment_ids = HashSet::new();
    for environment in &environments {
        environment
            .validate()
            .map_err(|error| PortError::invalid_input(format!("environment: {error}")))?;
        if !environment_ids.insert(environment.id.clone()) {
            return Err(PortError::invalid_input(format!(
                "duplicate environment id {}",
                environment.id
            )));
        }
    }

    let mut bindings = Vec::new();
    let mut binding_envs = Vec::new();
    let mut identities = HashSet::new();
    for raw in file.bindings {
        let manifest = raw.manifest.clone();
        // Отсутствующий manifest — не ошибка конфигурации: оператор мог не
        // установить движок. Binding сохраняется, discovery честно покажет
        // установку unavailable и не запустит процесс. Каталог/symlink/прочие
        // ошибки метаданных остаются fail-closed.
        let manifest_exists = match std::fs::symlink_metadata(&manifest) {
            Ok(meta) => {
                if !meta.file_type().is_file() {
                    return Err(PortError::permission_required(format!(
                        "binding.manifest не обычный файл: {}",
                        manifest.display()
                    )));
                }
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => {
                return Err(PortError::permission_required(format!(
                    "binding.manifest недоступен: {} ({error})",
                    manifest.display()
                )));
            }
        };
        let environment_id = EnvironmentId::new(&raw.environment_id).map_err(|error| {
            PortError::permission_required(format!("binding.environment_id: {error}"))
        })?;
        validate_token("binding.installation_id", &raw.installation_id)?;
        validate_token("binding.engine_id", &raw.engine_id)?;
        if !environment_ids.contains(&environment_id) {
            return Err(PortError::permission_required(format!(
                "binding.environment_id {} отсутствует в environments",
                environment_id
            )));
        }
        let identity = (
            environment_id.clone(),
            raw.installation_id.clone(),
            raw.engine_id.clone(),
        );
        if !identities.insert(identity) {
            return Err(PortError::permission_required(
                "duplicate binding identity (environment_id, installation_id, engine_id)",
            ));
        }
        validate_binding_env(&raw.engine_id, &raw.env)?;
        // Существующий манифест строго разбирается и сверяется с binding
        // engine_id ДО возврата конфига (а значит, до CoreState и spawn):
        // битый/неизвестный JSON, чужой kind или чужой engine — fail-closed.
        // Отсутствующий манифест (NotFound) остаётся deferred-unavailable.
        if manifest_exists {
            let parsed = crate::plugin_process::read_strict_manifest_file(&manifest)?;
            crate::plugin_process::validate_manifest_for_engine(&parsed, &raw.engine_id)?;
        }
        let binding = WatchBinding {
            manifest,
            environment_id,
            installation_id: raw.installation_id,
            engine_id: raw.engine_id,
        };
        if !raw.env.is_empty() {
            binding_envs.push(BindingEnv {
                binding: binding.clone(),
                env: raw.env,
            });
        }
        bindings.push(binding);
    }

    let mut grant_ids = HashSet::new();
    let mut grants = Vec::new();
    let now = SystemTime::now();
    for raw in file.grants {
        validate_token("grant.id", &raw.id)?;
        if !R7_OPERATOR_PERMISSIONS.contains(&raw.permission.as_str()) {
            return Err(PortError::permission_required(format!(
                "grant.permission {} не разрешён operator-конфигу",
                raw.permission
            )));
        }
        if !grant_ids.insert(raw.id.clone()) {
            return Err(PortError::permission_required(format!(
                "duplicate grant id {}",
                raw.id
            )));
        }
        raw.scope.validate()?;
        let covers_binding = bindings.iter().any(|binding| {
            binding.environment_id == raw.scope.environment_id
                && raw
                    .scope
                    .installation_id
                    .as_ref()
                    .map(|value| value == &binding.installation_id)
                    .unwrap_or(true)
                && raw
                    .scope
                    .engine_id
                    .as_ref()
                    .map(|value| value == &binding.engine_id)
                    .unwrap_or(true)
        });
        if !covers_binding {
            return Err(PortError::permission_required(
                "grant scope не соответствует ни одному operator binding",
            ));
        }
        let expires_at = UNIX_EPOCH
            .checked_add(Duration::from_millis(raw.expires_at_unix_ms))
            .ok_or_else(|| {
                PortError::permission_required(format!(
                    "grant {} expires_at_unix_ms вне диапазона",
                    raw.id
                ))
            })?;
        if expires_at <= now {
            return Err(PortError::permission_required(format!(
                "grant {} уже истёк",
                raw.id
            )));
        }
        grants.push(Grant {
            id: raw.id,
            permission: raw.permission,
            scope: raw.scope,
            expires_at,
        });
    }

    if let Some(server) = &file.mcp_server {
        let meta = std::fs::symlink_metadata(server).map_err(|error| {
            PortError::permission_required(format!("mcp_server недоступен: {error}"))
        })?;
        if !meta.file_type().is_file() {
            return Err(PortError::permission_required("mcp_server не обычный файл"));
        }
    }

    Ok(LoadedR7Config {
        bindings,
        binding_envs,
        environments,
        grants: GrantStore::from(grants),
        mcp_server: file.mcp_server,
        fixture_approvals: file.fixture_approvals,
    })
}

fn validate_binding_env(engine_id: &str, env: &BTreeMap<String, String>) -> Result<(), PortError> {
    if env.is_empty() {
        return Ok(());
    }
    let Some(allowed) = allowed_env_for_engine(engine_id) else {
        return Err(PortError::permission_required(format!(
            "binding.env запрещён: у движка {engine_id} нет разрешённых переменных"
        )));
    };
    if env.len() > allowed.len() {
        return Err(PortError::permission_required(
            "binding.env содержит слишком много переменных",
        ));
    }
    for (key, value) in env {
        if !allowed.contains(&key.as_str()) {
            return Err(PortError::permission_required(format!(
                "binding.env: переменная {key} не разрешена для движка {engine_id}"
            )));
        }
        // Не логируем значение: оно может быть путём или чувствительной
        // настройкой. Отклоняем только структурно небезопасные значения.
        if value.is_empty() || value.len() > 4096 {
            return Err(PortError::permission_required(format!(
                "binding.env.{key}: недопустимая длина значения"
            )));
        }
        if value.contains('\0') || value.contains('\n') || value.contains('\r') {
            return Err(PortError::permission_required(format!(
                "binding.env.{key}: значение содержит запрещённые символы"
            )));
        }
    }
    Ok(())
}

fn validate_token(field: &str, value: &str) -> Result<(), PortError> {
    if value.is_empty() || value.len() > 256 {
        return Err(PortError::permission_required(format!(
            "{field}: недопустимая длина"
        )));
    }
    if !value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':'))
    {
        return Err(PortError::permission_required(format!(
            "{field}: недопустимые символы"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn temp_dir() -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "hp-r7-config-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("tmp");
        path
    }

    fn shipped_manifest() -> PathBuf {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../adapters/pi/manifest.json");
        std::fs::canonicalize(path).expect("shipped manifest")
    }

    fn expires() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_millis() as u64
            + 120_000
    }

    fn valid_config() -> Value {
        json!({
            "bindings": [{
                "manifest": shipped_manifest().display().to_string(),
                "environment_id": "env-pi",
                "installation_id": "pi-install",
                "engine_id": "pi",
                "env": {"HARNESSPORT_PI_SESSIONS": "/tmp/sessions"}
            }],
            "environments": [{
                "id": "env-pi", "host_os": "linux", "kind": "wsl_distro",
                "locator": "fixture://pi", "state": "online"
            }],
            "grants": [{
                "id": "g-read", "permission": "session.read",
                "expires_at_unix_ms": expires(),
                "scope": {"environment_id": "env-pi"}
            }]
        })
    }

    fn load_value(dir: &std::path::Path, value: &Value) -> Result<LoadedR7Config, PortError> {
        let path = dir.join("r7.json");
        std::fs::write(&path, serde_json::to_vec(value).expect("json")).expect("write");
        load_r7_config_file(&path)
    }

    fn assert_rejected(value: Value, needle: &str) {
        let dir = temp_dir();
        let error = load_value(&dir, &value).expect_err("конфиг обязан быть отклонён");
        assert!(
            error.message.contains(needle),
            "ожидалось '{needle}', получено '{}'",
            error.message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn valid_config_keeps_allowlisted_env_per_binding() {
        let dir = temp_dir();
        let loaded = load_value(&dir, &valid_config()).expect("valid config");
        assert_eq!(loaded.bindings.len(), 1);
        assert_eq!(loaded.binding_envs.len(), 1);
        assert_eq!(
            loaded.binding_envs[0].env.get("HARNESSPORT_PI_SESSIONS"),
            Some(&"/tmp/sessions".to_string())
        );
        assert_eq!(loaded.environments.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_fields_and_wrong_types_fail_before_spawn() {
        let mut config = valid_config();
        config["unknown_top"] = json!(true);
        assert_rejected(config, "unknown field");

        let mut config = valid_config();
        config["bindings"][0]["extra"] = json!(1);
        assert_rejected(config, "unknown field");

        let mut config = valid_config();
        config["bindings"] = json!("not-an-array");
        assert_rejected(config, "invalid type");

        let mut config = valid_config();
        config["grants"][0]["scope"]["typo"] = json!("env-pi");
        assert_rejected(config, "unknown field");

        let mut config = valid_config();
        config["environments"][0]["typo"] = json!(true);
        assert_rejected(config, "unknown field");

        let mut config = valid_config();
        config["environments"][0] = json!({"id": "env-pi"});
        assert_rejected(config, "missing field");
    }

    #[test]
    fn unknown_permission_and_unpaired_scope_are_rejected() {
        let mut config = valid_config();
        config["grants"][0]["permission"] = json!("root.everything");
        assert_rejected(config, "не разрешён operator");

        let mut config = valid_config();
        config["grants"][0]["scope"] = json!({
            "environment_id": "env-pi",
            "installation_id": "pi-install"
        });
        assert_rejected(config, "installation_id и engine_id");

        let mut config = valid_config();
        config["grants"][0]["expires_at_unix_ms"] = json!(1);
        assert_rejected(config, "уже истёк");

        let mut config = valid_config();
        config["grants"][0]["scope"]["environment_id"] = json!("env-other");
        assert_rejected(config, "не соответствует ни одному");
    }

    #[test]
    fn env_allowlist_is_engine_specific_and_excludes_fixture_vars() {
        let mut config = valid_config();
        config["bindings"][0]["env"] = json!({"PATH": "/tmp"});
        assert_rejected(config, "не разрешена для движка");

        let mut config = valid_config();
        config["bindings"][0]["env"] = json!({"R7_FIXTURE_SEND": "0"});
        assert_rejected(config, "не разрешена для движка");

        let mut config = valid_config();
        config["bindings"][0]["env"] = json!({"HARNESSPORT_CODEX_SESSIONS": "/tmp"});
        assert_rejected(config, "не разрешена для движка");

        let mut config = valid_config();
        config["bindings"][0]["env"] = json!({"HARNESSPORT_PI_SESSIONS": "bad\nvalue"});
        assert_rejected(config, "запрещённые символы");

        let mut config = valid_config();
        config["bindings"][0]["env"] = json!({"HARNESSPORT_PI_SESSIONS": ""});
        assert_rejected(config, "недопустимая длина");
    }

    #[test]
    fn binding_identity_manifest_and_grant_ids_are_validated() {
        let mut config = valid_config();
        let duplicate = config["bindings"][0].clone();
        config["bindings"].as_array_mut().unwrap().push(duplicate);
        assert_rejected(config, "duplicate binding identity");

        let mut config = valid_config();
        config["bindings"][0]["engine_id"] = json!("bad engine");
        assert_rejected(config, "недопустимые символы");

        let mut config = valid_config();
        config["grants"][0]["id"] = json!("bad/id");
        assert_rejected(config, "недопустимые символы");
    }

    #[test]
    fn missing_manifest_is_deferred_to_runtime_unavailable() {
        let dir = temp_dir();
        let mut config = valid_config();
        config["bindings"][0]["manifest"] = json!(
            dir.join("not-installed-manifest.json")
                .display()
                .to_string()
        );
        let loaded = load_value(&dir, &config).expect("missing manifest accepted");
        assert_eq!(loaded.bindings.len(), 1);
        assert_eq!(
            loaded.bindings[0].manifest,
            dir.join("not-installed-manifest.json"),
            "binding path must be preserved for runtime unavailable"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_type_manifest_and_symlink_fail_closed() {
        let dir = temp_dir();
        let manifest_dir = dir.join("manifest-dir");
        std::fs::create_dir(&manifest_dir).expect("dir");
        let mut config = valid_config();
        config["bindings"][0]["manifest"] = json!(manifest_dir.display().to_string());
        let error = load_value(&dir, &config).expect_err("directory manifest rejected");
        assert!(
            error.message.contains("binding.manifest не обычный файл"),
            "{}",
            error.message
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let real = dir.join("real-manifest.json");
            std::fs::write(&real, "{}").expect("real");
            let link = dir.join("link-manifest.json");
            symlink(&real, &link).expect("symlink");
            let mut config = valid_config();
            config["bindings"][0]["manifest"] = json!(link.display().to_string());
            let error = load_value(&dir, &config).expect_err("symlink manifest rejected");
            assert!(
                error.message.contains("binding.manifest не обычный файл"),
                "{}",
                error.message
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dsh_fixture_env_is_rejected_by_production_allowlist() {
        let dir = temp_dir();
        let dsh_manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../adapters/dsh/manifest.json");
        let canonical = std::fs::canonicalize(dsh_manifest).expect("dsh manifest");
        for key in [
            "HARNESSPORT_DSH_FOLLOW_FIXTURE",
            "HARNESSPORT_DSH_FIXTURE_PROMPT_COUNTER",
            "HARNESSPORT_DSH_FIXTURE_PROMPT_MODE",
            "HARNESSPORT_DSH_FIXTURE_LAUNCH_TRACE",
            "HARNESSPORT_DSH_FIXTURE_TRANSPORTS",
        ] {
            let mut config = valid_config();
            config["bindings"][0]["engine_id"] = json!("dsh");
            config["bindings"][0]["manifest"] = json!(canonical.display().to_string());
            config["bindings"][0]["env"] = json!({key: "1"});
            let error = load_value(&dir, &config).expect_err("fixture env rejected");
            assert!(
                error.message.contains("не разрешена для движка"),
                "{key}: {}",
                error.message
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_manifest(dir: &std::path::Path, value: &Value) -> PathBuf {
        let path = dir.join("manifest.json");
        std::fs::write(&path, serde_json::to_vec(value).expect("manifest json"))
            .expect("manifest write");
        path
    }

    fn strict_manifest(engine: &str) -> Value {
        json!({
            "id": "harnessport-test",
            "kind": "engine-adapter",
            "version": "0.1.0",
            "sdk_api": "1",
            "engine": engine,
            "entry": ["node", "counter.mjs"],
            "permissions": ["session.read"]
        })
    }

    /// Создаёт валидный config для binding pi с манифестом из `dir` и
    /// counter-скриптом, который пишет файл при любом spawn.
    fn config_with_manifest(dir: &std::path::Path, manifest: &std::path::Path) -> Value {
        let mut config = valid_config();
        config["bindings"][0]["manifest"] = json!(manifest.display().to_string());
        let counter = dir.join("spawn-counter.log");
        let script = dir.join("counter.mjs");
        let counter_literal = serde_json::to_string(&counter.display().to_string()).expect("lit");
        std::fs::write(
            &script,
            format!(
                "import {{ appendFileSync }} from 'node:fs';\nappendFileSync({counter_literal}, 'spawn\\n');\n"
            ),
        )
        .expect("counter script");
        config
    }

    #[test]
    fn strict_manifest_is_parsed_and_matched_to_binding_engine_before_spawn() {
        let dir = temp_dir();
        // Валидный манифест с точным engine — конфиг принимается.
        let manifest = write_manifest(&dir, &strict_manifest("pi"));
        let config = config_with_manifest(&dir, &manifest);
        load_value(&dir, &config).expect("valid manifest accepted");

        // Чужой engine — fail-closed; процесс не запускается.
        let dir = temp_dir();
        let manifest = write_manifest(&dir, &strict_manifest("dsh"));
        let error = load_value(&dir, &config_with_manifest(&dir, &manifest))
            .expect_err("manifest.engine обязан совпасть с binding");
        assert!(
            error.message.contains("manifest.engine"),
            "{}",
            error.message
        );
        assert!(
            !dir.join("spawn-counter.log").exists(),
            "манифест не должен запускаться"
        );
        let _ = std::fs::remove_dir_all(&dir);

        // Неизвестное поле файла — strict parse до spawn.
        let dir = temp_dir();
        let mut invalid = strict_manifest("pi");
        invalid["extra"] = json!(true);
        let manifest = write_manifest(&dir, &invalid);
        let error = load_value(&dir, &config_with_manifest(&dir, &manifest))
            .expect_err("unknown manifest field");
        assert!(error.message.contains("unknown field"), "{}", error.message);
        assert!(!dir.join("spawn-counter.log").exists());
        let _ = std::fs::remove_dir_all(&dir);

        // Битый JSON — fail-closed.
        let dir = temp_dir();
        let manifest = dir.join("manifest.json");
        std::fs::write(&manifest, r#"{"id":"broken"#).expect("broken json");
        let error = load_value(&dir, &config_with_manifest(&dir, &manifest))
            .expect_err("malformed manifest json");
        assert!(error.message.contains("манифест JSON"), "{}", error.message);
        assert!(!dir.join("spawn-counter.log").exists());
        let _ = std::fs::remove_dir_all(&dir);

        // RuntimeProvider не обслуживается ProcessAdapter.
        let dir = temp_dir();
        let mut wrong_kind = strict_manifest("pi");
        wrong_kind["kind"] = json!("runtime-provider");
        let manifest = write_manifest(&dir, &wrong_kind);
        let error = load_value(&dir, &config_with_manifest(&dir, &manifest))
            .expect_err("runtime-provider rejected");
        assert_eq!(error.code, ErrorCode::Unsupported, "{}", error.message);
        assert!(error.message.contains("EngineAdapter"), "{}", error.message);
        assert!(!dir.join("spawn-counter.log").exists());
        let _ = std::fs::remove_dir_all(&dir);

        // Несовместимый sdk_api и неизвестное permission отклоняются.
        let dir = temp_dir();
        let mut bad_sdk = strict_manifest("pi");
        bad_sdk["sdk_api"] = json!("999");
        let manifest = write_manifest(&dir, &bad_sdk);
        let error = load_value(&dir, &config_with_manifest(&dir, &manifest))
            .expect_err("incompatible sdk_api");
        assert!(error.message.contains("sdkApi"), "{}", error.message);
        assert!(!dir.join("spawn-counter.log").exists());
        let _ = std::fs::remove_dir_all(&dir);

        let dir = temp_dir();
        let mut bad_permission = strict_manifest("pi");
        bad_permission["permissions"] = json!(["root.everything"]);
        let manifest = write_manifest(&dir, &bad_permission);
        let error = load_value(&dir, &config_with_manifest(&dir, &manifest))
            .expect_err("unknown permission");
        assert!(
            error.message.contains("неизвестное разрешение"),
            "{}",
            error.message
        );
        assert!(!dir.join("spawn-counter.log").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
