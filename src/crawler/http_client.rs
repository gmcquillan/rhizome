use anyhow::Result;
use reqwest::{Client, Response, StatusCode};
use std::time::Duration;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum HttpError {
    #[error("Request failed: {0}")]
    RequestFailed(#[from] reqwest::Error),
    #[error("Rate limited (status {status})")]
    RateLimited {
        status: u16,
        retry_after: Option<u64>,
    },
    #[error("Server error (status {0})")]
    ServerError(u16),
    #[error("Client error (status {0})")]
    ClientError(u16),
    #[error("Blocked by robots.txt")]
    BlockedByRobots,
}

#[derive(Debug, Clone)]
pub struct FetchResult {
    pub url: String,
    pub final_url: String,
    pub status: u16,
    pub content_type: Option<String>,
    pub body: String,
}

pub struct HttpClient {
    client: Client,
    user_agent: String,
}

impl HttpClient {
    pub fn new(user_agent: &str, timeout_secs: u64) -> Result<Self> {
        let client = Client::builder()
            .user_agent(user_agent)
            .timeout(Duration::from_secs(timeout_secs))
            .connect_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(10)
            .gzip(true)
            .brotli(true)
            .deflate(true)
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()?;

        Ok(Self {
            client,
            user_agent: user_agent.to_string(),
        })
    }

    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    pub async fn fetch(&self, url: &str) -> Result<FetchResult, HttpError> {
        let response = self.client.get(url).send().await?;
        self.handle_response(url, response).await
    }

    pub async fn fetch_robots(&self, domain: &str) -> Result<Option<String>> {
        let robots_url = format!("https://{}/robots.txt", domain);

        match self.client.get(&robots_url).send().await {
            Ok(response) => {
                if response.status().is_success() {
                    Ok(Some(response.text().await?))
                } else {
                    // No robots.txt or not accessible - allow all
                    Ok(None)
                }
            }
            Err(_) => {
                // Try HTTP if HTTPS fails
                let robots_url = format!("http://{}/robots.txt", domain);
                match self.client.get(&robots_url).send().await {
                    Ok(response) => {
                        if response.status().is_success() {
                            Ok(Some(response.text().await?))
                        } else {
                            Ok(None)
                        }
                    }
                    Err(_) => Ok(None),
                }
            }
        }
    }

    async fn handle_response(
        &self,
        original_url: &str,
        response: Response,
    ) -> Result<FetchResult, HttpError> {
        let final_url = response.url().to_string();
        let status = response.status();
        let status_code = status.as_u16();

        // Check for rate limiting
        if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok());

            return Err(HttpError::RateLimited {
                status: status_code,
                retry_after,
            });
        }

        // Check for server errors
        if status.is_server_error() {
            return Err(HttpError::ServerError(status_code));
        }

        // Check for client errors
        if status.is_client_error() {
            return Err(HttpError::ClientError(status_code));
        }

        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        let body = response.text().await?;

        Ok(FetchResult {
            url: original_url.to_string(),
            final_url,
            status: status_code,
            content_type,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_client_creation() {
        let client = HttpClient::new("TestBot/1.0", 30).unwrap();
        assert_eq!(client.user_agent(), "TestBot/1.0");
    }
}
