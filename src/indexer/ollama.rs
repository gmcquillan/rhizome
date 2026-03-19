use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tracing::{debug, warn};

const EMBEDDING_DIMENSION: usize = 768;
const SEARCH_DOCUMENT_PREFIX: &str = "search_document: ";
const SEARCH_QUERY_PREFIX: &str = "search_query: ";
/// Maximum number of texts to embed in a single Ollama API call.
const EMBED_BATCH_SIZE: usize = 16;

#[derive(Debug, Serialize)]
struct EmbeddingRequest {
    model: String,
    prompt: String,
}

#[derive(Debug, Deserialize)]
struct EmbeddingResponse {
    embedding: Vec<f32>,
}

pub struct OllamaClient {
    client: reqwest::Client,
    base_url: String,
    model: String,
}

impl OllamaClient {
    pub fn new(base_url: &str, model: &str) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            model: model.to_string(),
        }
    }

    pub async fn embed_document(&self, text: &str) -> Result<Vec<f32>> {
        let prefixed_text = format!("{}{}", SEARCH_DOCUMENT_PREFIX, text);
        self.embed(&prefixed_text).await
    }

    pub async fn embed_query(&self, query: &str) -> Result<Vec<f32>> {
        let prefixed_text = format!("{}{}", SEARCH_QUERY_PREFIX, query);
        self.embed(&prefixed_text).await
    }

    async fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let url = format!("{}/api/embeddings", self.base_url);

        let request = EmbeddingRequest {
            model: self.model.clone(),
            prompt: text.to_string(),
        };

        debug!("Embedding text of length {} chars", text.len());

        let response = self.client.post(&url).json(&request).send().await?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(anyhow!("Ollama API error {}: {}", status, body));
        }

        let result: EmbeddingResponse = response.json().await?;

        if result.embedding.len() != EMBEDDING_DIMENSION {
            warn!(
                "Unexpected embedding dimension: {} (expected {})",
                result.embedding.len(),
                EMBEDDING_DIMENSION
            );
        }

        Ok(result.embedding)
    }

    /// Embed a batch of texts in a single API call to Ollama.
    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let prefixed: Vec<String> = texts
            .iter()
            .map(|t| format!("{}{}", SEARCH_DOCUMENT_PREFIX, t))
            .collect();

        let url = format!("{}/api/embed", self.base_url);
        let body = serde_json::json!({
            "model": self.model,
            "input": prefixed,
        });

        let response = self.client.post(&url).json(&body).send().await?;

        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            return Err(anyhow!("Ollama embed batch failed ({}): {}", status, text));
        }

        let result: serde_json::Value = response.json().await?;

        let embeddings = result
            .get("embeddings")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow!("Missing 'embeddings' in Ollama response"))?;

        let mut vecs = Vec::with_capacity(embeddings.len());
        for emb in embeddings {
            let floats: Vec<f32> = emb
                .as_array()
                .ok_or_else(|| anyhow!("Invalid embedding format"))?
                .iter()
                .map(|v| v.as_f64().unwrap_or(0.0) as f32)
                .collect();
            vecs.push(floats);
        }

        if vecs.len() != texts.len() {
            return Err(anyhow!(
                "Embedding count mismatch: got {} for {} inputs",
                vecs.len(),
                texts.len()
            ));
        }

        Ok(vecs)
    }

    pub async fn embed_documents_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let mut all_embeddings = Vec::with_capacity(texts.len());
        let total_batches = (texts.len() + EMBED_BATCH_SIZE - 1) / EMBED_BATCH_SIZE;

        for (batch_idx, batch) in texts.chunks(EMBED_BATCH_SIZE).enumerate() {
            debug!(
                "Embedding batch {}/{} ({} texts)",
                batch_idx + 1,
                total_batches,
                batch.len()
            );

            let batch_vec: Vec<String> = batch.to_vec();
            let mut retries = 0;
            let max_retries = 3;

            loop {
                match self.embed_batch(&batch_vec).await {
                    Ok(embeddings) => {
                        all_embeddings.extend(embeddings);
                        break;
                    }
                    Err(e) => {
                        retries += 1;
                        if retries >= max_retries {
                            return Err(anyhow!(
                                "Embedding batch {} failed after {} retries: {}",
                                batch_idx,
                                max_retries,
                                e
                            ));
                        }
                        warn!(
                            "Embedding batch {} failed (retry {}/{}): {}",
                            batch_idx, retries, max_retries, e
                        );
                        tokio::time::sleep(Duration::from_secs(2_u64.pow(retries))).await;
                    }
                }
            }
        }

        Ok(all_embeddings)
    }

    pub async fn check_health(&self) -> Result<bool> {
        let url = format!("{}/api/tags", self.base_url);

        match self.client.get(&url).send().await {
            Ok(response) => Ok(response.status().is_success()),
            Err(_) => Ok(false),
        }
    }

    pub async fn check_model_available(&self) -> Result<bool> {
        let url = format!("{}/api/tags", self.base_url);

        let response = self.client.get(&url).send().await?;

        if !response.status().is_success() {
            return Ok(false);
        }

        #[derive(Deserialize)]
        struct ModelList {
            models: Vec<ModelInfo>,
        }

        #[derive(Deserialize)]
        struct ModelInfo {
            name: String,
        }

        let models: ModelList = response.json().await?;

        Ok(models.models.iter().any(|m| {
            m.name == self.model || m.name.starts_with(&format!("{}:", self.model))
        }))
    }

    pub fn embedding_dimension(&self) -> usize {
        EMBEDDING_DIMENSION
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_client_creation() {
        let client = OllamaClient::new("http://localhost:11434", "nomic-embed-text");
        assert_eq!(client.base_url, "http://localhost:11434");
        assert_eq!(client.model, "nomic-embed-text");
        assert_eq!(client.embedding_dimension(), 768);
    }

    #[test]
    fn test_trailing_slash_removed() {
        let client = OllamaClient::new("http://localhost:11434/", "nomic-embed-text");
        assert_eq!(client.base_url, "http://localhost:11434");
    }

    #[tokio::test]
    async fn test_health_check_no_server() {
        let client = OllamaClient::new("http://localhost:99999", "nomic-embed-text");
        let result = client.check_health().await.unwrap();
        assert!(!result);
    }
}
