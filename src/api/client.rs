use anyhow::{Context, Result};
use reqwest::{Client, Method, Response};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::time::Duration;

use crate::config::{Credentials, Network};
use super::auth::{generate_signature, get_timestamp};
use super::error::ApiError;

const API_VERSION: &str = "v3";
const USER_AGENT: &str = concat!("lnmarkets-cli/", env!("CARGO_PKG_VERSION"));

/// The API checks the signature against `JSON.stringify` of the parsed body, which
/// writes `10.0` as `10`. Exponents (below 1e-5, above 2^53) would still differ.
fn js_json(body: &impl Serialize) -> serde_json::Result<String> {
    fn integral_floats_to_ints(value: &mut Value) {
        const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
        match value {
            Value::Number(number) if number.is_f64() => {
                if let Some(float) = number.as_f64() {
                    if float.fract() == 0.0 && float.abs() <= MAX_SAFE_INTEGER {
                        *value = Value::from(float as i64);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(integral_floats_to_ints),
            Value::Object(fields) => fields.values_mut().for_each(integral_floats_to_ints),
            _ => {}
        }
    }

    let mut value = serde_json::to_value(body)?;
    integral_floats_to_ints(&mut value);
    serde_json::to_string(&value)
}

#[derive(Debug, Clone)]
pub struct LnmClient {
    client: Client,
    base_url: String,
    credentials: Option<Credentials>,
}

impl LnmClient {
    pub fn new(network: Network, credentials: Option<Credentials>) -> Result<Self> {
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(30))
            .build()
            .context("Failed to create HTTP client")?;

        Ok(Self {
            client,
            base_url: network.base_url().to_string(),
            credentials,
        })
    }

    #[cfg(test)]
    pub fn with_base_url(self, base_url: String) -> Self {
        Self { base_url, ..self }
    }

    pub fn has_credentials(&self) -> bool {
        self.credentials.as_ref().is_some_and(Credentials::is_complete)
    }

    /// Make an authenticated request
    pub async fn request<T, B>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<T>
    where
        T: DeserializeOwned,
        B: Serialize,
    {
        let response = self.raw_request(method, path, body).await?;
        self.handle_response(response).await
    }

    /// Make a public (unauthenticated) request
    pub async fn public_request<T>(&self, method: Method, path: &str) -> Result<T>
    where
        T: DeserializeOwned,
    {
        let url = format!("{}/{}/{}", self.base_url, API_VERSION, path.trim_start_matches('/'));

        let response = self.client
            .request(method, &url)
            .header("Content-Type", "application/json")
            .send()
            .await
            .context("Failed to send request")?;

        self.handle_response(response).await
    }

    async fn raw_request<B>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<Response>
    where
        B: Serialize,
    {
        let creds = self.credentials.as_ref()
            .ok_or_else(|| anyhow::anyhow!("Authentication required. Run 'lnmarkets auth login' first."))?;

        let api_key = creds.api_key.as_ref()
            .ok_or_else(|| anyhow::anyhow!("API key not configured"))?;
        let api_secret = creds.api_secret.as_ref()
            .ok_or_else(|| anyhow::anyhow!("API secret not configured"))?;
        let passphrase = creds.passphrase.as_ref()
            .ok_or_else(|| anyhow::anyhow!("Passphrase not configured"))?;

        // Split path and query string
        let (path_only, query_string) = if let Some(idx) = path.find('?') {
            (&path[..idx], Some(&path[idx + 1..]))
        } else {
            (path, None)
        };

        let full_path = format!("/{}/{}", API_VERSION, path_only.trim_start_matches('/'));
        let url = if let Some(qs) = query_string {
            format!("{}{}?{}", self.base_url, full_path, qs)
        } else {
            format!("{}{}", self.base_url, full_path)
        };

        // Build the data string for signature: either body JSON or query string
        let body_str = match body {
            Some(b) => js_json(b).context("Failed to serialize request body")?,
            None => String::new(),
        };

        // For signature: timestamp + method + path + (body or query_string)
        // Note: query_string must include '?' prefix as url.search does
        let data_for_signature = if !body_str.is_empty() {
            body_str.clone()
        } else if let Some(qs) = query_string {
            format!("?{}", qs)
        } else {
            String::new()
        };

        let timestamp = get_timestamp();
        let signature = generate_signature(
            api_secret,
            timestamp,
            method.as_str(),
            &full_path,
            &data_for_signature,
        );

        let mut request = self.client
            .request(method, &url)
            .header("LNM-ACCESS-KEY", api_key)
            .header("LNM-ACCESS-SIGNATURE", signature)
            .header("LNM-ACCESS-PASSPHRASE", passphrase)
            .header("LNM-ACCESS-TIMESTAMP", timestamp.to_string());

        if !body_str.is_empty() {
            request = request
                .header("Content-Type", "application/json")
                .body(body_str);
        }

        request.send().await.context("Failed to send request")
    }

    async fn handle_response<T: DeserializeOwned>(&self, response: Response) -> Result<T> {
        let status = response.status();
        let body = response.text().await.context("Failed to read response body")?;

        if !status.is_success() {
            // Try to parse error response
            if let Ok(api_error) = serde_json::from_str::<ApiError>(&body) {
                return Err(api_error.into());
            }
            anyhow::bail!("API error ({}): {}", status, body);
        }

        serde_json::from_str(&body)
            .with_context(|| format!("Failed to parse response: {}", body))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::js_json;

    #[test]
    fn numbers_are_written_as_javascript_does() {
        let body = json!({ "a": 10.0, "b": 0.05, "c": [{ "d": -3.0 }], "e": 7 });

        assert_eq!(js_json(&body).unwrap(), r#"{"a":10,"b":0.05,"c":[{"d":-3}],"e":7}"#);
    }
}
