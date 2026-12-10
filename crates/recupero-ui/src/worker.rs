//! Calls to the worker's internal API (see [`recupero_config::api`]).

use std::time::Duration;

use ureq::Agent;

/// Largest answer taken from the worker.
const MAX_ANSWER: u64 = 16 * 1024 * 1024;

pub struct Worker {
    base: String,
    agent: Agent,
}

/// An answer: status code and JSON body.
pub type Answer = (u16, Vec<u8>);

impl Worker {
    /// `base` is the worker's API address, `http://host:port`.
    pub fn new(base: &str) -> Result<Self, String> {
        if !base.starts_with("http://") {
            return Err("the worker URL must start with http://".to_owned());
        }
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(5)))
            // A preview reads every calendar and plans.
            .timeout_global(Some(Duration::from_mins(3)))
            .build()
            .new_agent();
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            agent,
        })
    }

    /// Sends one request to `/v1<path>`; blocks.
    pub fn call(&self, method: &str, path: &str, body: Option<&[u8]>) -> Result<Answer, String> {
        let url = format!("{}{}{path}", self.base, recupero_config::api::API_PREFIX);
        let result = match (method, body) {
            ("GET", _) => self.agent.get(&url).call(),
            ("DELETE", _) => self.agent.delete(&url).call(),
            ("POST", body) => self
                .agent
                .post(&url)
                .header("Content-Type", "application/json")
                .send(body.unwrap_or_default()),
            _ => return Err(format!("unsupported method {method}")),
        };
        let mut response = result.map_err(|e| format!("the worker is not reachable: {e}"))?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER)
            .read_to_vec()
            .map_err(|e| format!("cannot read the worker's answer: {e}"))?;
        Ok((status, body))
    }
}
