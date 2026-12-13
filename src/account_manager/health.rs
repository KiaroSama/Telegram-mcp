use super::{config_digest, label_for, read_config, session_validate};
use crate::state::State;
use anyhow::{Context, Result, bail};
use rand::RngExt;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

fn status(name: &str) -> Value {
    json!({"status":name,"repairable":matches!(name,"unauthorized"|"revoked"|"invalid")})
}

pub(crate) fn status_json(name: &str, digest: &str, user_id: Option<String>) -> Value {
    let mut answer = status(name);
    answer["config_digest"] = json!(digest);
    if let Some(id) = user_id {
        answer["user_id"] = Value::String(id);
    }
    answer
}

enum HealthHttpError {
    ConnectFailed,
    Other(anyhow::Error),
}

fn validate_endpoint(endpoint: &url::Url) -> Result<()> {
    let loopback = match endpoint.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    };
    if !matches!(endpoint.scheme(), "http" | "https")
        || !loopback
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.fragment().is_some()
    {
        bail!("Private service discovery must name a loopback HTTP or HTTPS endpoint");
    }
    Ok(())
}

/// Authenticate a bounded health response without sending any reusable bearer.
pub(crate) async fn authenticated_health_request(
    endpoint: url::Url,
    discovery: &Value,
) -> Result<Value> {
    authenticated_health_request_detailed(endpoint, discovery)
        .await
        .map_err(|error| match error {
            HealthHttpError::ConnectFailed => {
                anyhow::anyhow!("Shared service refused the connection")
            }
            HealthHttpError::Other(error) => error,
        })
}

async fn authenticated_health_request_detailed(
    endpoint: url::Url,
    discovery: &Value,
) -> Result<Value, HealthHttpError> {
    health_request(endpoint, discovery).await.map_err(|error| {
        // TLS and timeouts may also be connect errors. Only TCP refusal proves absence.
        if error
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|e| e.is_connect() && !e.is_timeout())
            && error.chain().any(|cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused)
            })
        {
            HealthHttpError::ConnectFailed
        } else {
            HealthHttpError::Other(error)
        }
    })
}

async fn health_request(endpoint: url::Url, discovery: &Value) -> Result<Value> {
    validate_endpoint(&endpoint)?;
    if discovery["health_protocol"].as_u64() != Some(2) {
        bail!("Shared service health protocol is unverified; restart its owned service");
    }
    let token = discovery["token"]
        .as_str()
        .filter(|token| {
            (32..=4096).contains(&token.len())
                && token.bytes().all(|byte| (33..=126).contains(&byte))
        })
        .context("Invalid service authentication token")?;
    let nonce = rand::rng()
        .random::<[u8; 32]>()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let mut target = endpoint.path().to_owned();
    if let Some(query) = endpoint.query() {
        target.push('?');
        target.push_str(query);
    }
    let proof = crate::server::health_request_proof(token, &nonce, &target);
    let client = crate::server::local_http_client(discovery["certificate_pem"].as_str())?;
    tokio::time::timeout(Duration::from_secs(40), async {
        let mut response = client
            .get(endpoint)
            .timeout(Duration::from_secs(40))
            .header("x-telegram-health-nonce", &nonce)
            .header("x-telegram-health-proof", proof)
            .send()
            .await?;
        let status = response.status().as_u16();
        let response_proof = response
            .headers()
            .get("x-telegram-health-proof")
            .and_then(|value| value.to_str().ok())
            .context("Health response has no authentication proof")?
            .to_owned();
        const LIMIT: usize = 65_536;
        if response
            .content_length()
            .is_some_and(|length| length > LIMIT as u64)
        {
            bail!("Health response exceeds its byte limit");
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > LIMIT.saturating_sub(body.len()) {
                bail!("Health response exceeds its byte limit");
            }
            body.extend_from_slice(&chunk);
        }
        crate::server::verify_health_response(
            token,
            &nonce,
            &target,
            status,
            &body,
            &response_proof,
        )?;
        if !(200..300).contains(&status) {
            bail!("Authenticated health service returned a failure status");
        }
        Ok(serde_json::from_slice(&body)?)
    })
    .await
    .context("Health request exceeded its deadline")?
}

pub async fn session_health(env_file: &Path, key: &str) -> Result<Value> {
    let state = State::global()?;
    session_health_with_state(&state, env_file, key).await
}

/// Explicit state ownership keeps health tests and embedders off ambient user data.
pub async fn session_health_with_state(state: &State, env_file: &Path, key: &str) -> Result<Value> {
    session_health_internal(state, env_file, key, false).await
}

pub async fn session_health_probe(env_file: &Path, key: &str) -> Result<Value> {
    let state = State::global()?;
    session_health_probe_with_state(&state, env_file, key).await
}

pub async fn session_health_probe_with_state(
    state: &State,
    env_file: &Path,
    key: &str,
) -> Result<Value> {
    session_health_internal(state, env_file, key, true).await
}

async fn session_health_internal(
    state: &State,
    env_file: &Path,
    key: &str,
    probe: bool,
) -> Result<Value> {
    let label = if key == "TELEGRAM_SESSION_STRINGS" {
        "default".to_owned()
    } else {
        label_for(key)?
    };
    let snapshot = read_config(env_file)?;
    let Some(value) = snapshot.values.get(key).filter(|v| !v.is_empty()) else {
        return Ok(status("invalid"));
    };
    let digest = config_digest(value);
    if key == "TELEGRAM_SESSION_STRINGS" {
        let pool = crate::backend::pooled_sessions(&snapshot);
        if pool.is_empty()
            || pool
                .iter()
                .any(|candidate| session_validate(&candidate.value) != "valid")
        {
            return Ok(status("invalid"));
        }
    } else if key.starts_with("TELEGRAM_SESSION_STRING") && session_validate(value) != "valid" {
        return Ok(status("invalid"));
    }
    if !probe
        && key.starts_with("TELEGRAM_SESSION_NAME")
        && !state.root().join(format!("{label}.session.json")).is_file()
        && ![
            snapshot.path.parent().unwrap_or(Path::new(".")),
            state.root(),
        ]
        .into_iter()
        .flat_map(|base| {
            let path = base.join(value);
            [
                path.clone(),
                std::path::PathBuf::from(format!("{}.session", path.display())),
            ]
        })
        .any(|path| path.is_file())
    {
        return Ok(status("invalid"));
    }
    let discovery = state.read_json("http-service.json", Value::Null)?;
    let direct = || crate::backend::probe_session_health(state, &label, &snapshot, key, &digest);
    if probe && discovery.is_null() {
        return Ok(direct().await);
    }
    if discovery["health_protocol"].as_u64() != Some(2) {
        return Ok(status_json("unknown", &digest, None));
    }
    let mut endpoint = url::Url::parse(
        discovery["url"]
            .as_str()
            .context("Service discovery has no URL")?,
    )?;
    validate_endpoint(&endpoint)?;
    endpoint.set_path("/health");
    endpoint.set_query(None);
    endpoint
        .query_pairs_mut()
        .append_pair("account", &label)
        .append_pair("config_key", key)
        .append_pair("config_digest", &digest);
    if probe {
        endpoint.query_pairs_mut().append_pair("probe", "1");
    }
    let answer = match authenticated_health_request_detailed(endpoint, &discovery).await {
        Ok(answer) => answer,
        Err(HealthHttpError::ConnectFailed) if probe => return Ok(direct().await),
        Err(_) => return Ok(status_json("busy", &digest, None)),
    };
    let Some(
        name
        @ ("healthy" | "unauthorized" | "revoked" | "invalid" | "network" | "unknown" | "busy"),
    ) = answer["status"].as_str()
    else {
        return Ok(status_json("busy", &digest, None));
    };
    // A different active generation cannot testify about this configuration.
    if answer["config_digest"].as_str() != Some(&digest)
        || answer["config_key"].as_str() != Some(key)
    {
        return Ok(status_json("unknown", &digest, None));
    }
    let mut result = status_json(name, &digest, None);
    if let Some(id) = answer.get("user_id") {
        result["user_id"] = id.clone();
    }
    Ok(result)
}
