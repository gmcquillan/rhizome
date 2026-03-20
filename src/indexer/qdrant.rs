use anyhow::{anyhow, Result};
use qdrant_client::qdrant::{
    Condition, CreateCollectionBuilder, DeletePointsBuilder, Distance, Filter, PointStruct,
    ScalarQuantizationBuilder, SearchPointsBuilder, UpsertPointsBuilder, VectorParamsBuilder,
};
use qdrant_client::Qdrant;
use std::collections::HashMap;
use tracing::{debug, info};
use uuid::Uuid;

const COLLECTION_NAME: &str = "rhizome_pages";
const EMBEDDING_DIMENSION: u64 = 768;

pub struct QdrantClient {
    client: Qdrant,
}

#[derive(Debug, Clone)]
pub struct IndexedChunk {
    pub id: String,
    pub url: String,
    pub title: String,
    pub chunk_text: String,
    pub chunk_index: usize,
    pub page_id: Uuid,
    pub quality_score: f32,
    pub content_simhash: u64,
}

#[derive(Debug, Clone)]
pub struct SearchResult {
    pub id: String,
    pub url: String,
    pub title: String,
    pub chunk_text: String,
    pub chunk_index: usize,
    pub score: f32,
    pub quality_score: f32,
    pub content_simhash: u64,
}

impl QdrantClient {
    pub async fn new(url: &str) -> Result<Self> {
        let client = Qdrant::from_url(url).build()?;
        Ok(Self { client })
    }

    pub async fn ensure_collection(&self) -> Result<()> {
        let collections = self.client.list_collections().await?;

        let exists = collections
            .collections
            .iter()
            .any(|c| c.name == COLLECTION_NAME);

        if !exists {
            info!("Creating Qdrant collection: {}", COLLECTION_NAME);

            self.client
                .create_collection(
                    CreateCollectionBuilder::new(COLLECTION_NAME)
                        .vectors_config(VectorParamsBuilder::new(
                            EMBEDDING_DIMENSION,
                            Distance::Cosine,
                        ))
                        .quantization_config(ScalarQuantizationBuilder::default()),
                )
                .await?;

            info!("Collection created successfully");
        } else {
            debug!("Collection already exists");
        }

        Ok(())
    }

    pub async fn upsert_chunks(
        &self,
        chunks: &[IndexedChunk],
        embeddings: &[Vec<f32>],
    ) -> Result<()> {
        if chunks.len() != embeddings.len() {
            return Err(anyhow!(
                "Chunks and embeddings count mismatch: {} vs {}",
                chunks.len(),
                embeddings.len()
            ));
        }

        let points: Vec<PointStruct> = chunks
            .iter()
            .zip(embeddings.iter())
            .map(|(chunk, embedding)| {
                let payload: HashMap<String, qdrant_client::qdrant::Value> = [
                    ("url".to_string(), chunk.url.clone().into()),
                    ("title".to_string(), chunk.title.clone().into()),
                    ("chunk_text".to_string(), chunk.chunk_text.clone().into()),
                    ("chunk_index".to_string(), (chunk.chunk_index as i64).into()),
                    ("page_id".to_string(), chunk.page_id.to_string().into()),
                    ("quality_score".to_string(), (chunk.quality_score as f64).into()),
                    ("content_simhash".to_string(), (chunk.content_simhash as i64).into()),
                ]
                .into_iter()
                .collect();

                PointStruct::new(chunk.id.clone(), embedding.clone(), payload)
            })
            .collect();

        debug!("Upserting {} points to Qdrant", points.len());

        self.client
            .upsert_points(UpsertPointsBuilder::new(COLLECTION_NAME, points))
            .await?;

        Ok(())
    }

    pub async fn search(&self, embedding: &[f32], limit: usize) -> Result<Vec<SearchResult>> {
        let results = self
            .client
            .search_points(
                SearchPointsBuilder::new(COLLECTION_NAME, embedding.to_vec(), limit as u64)
                    .with_payload(true),
            )
            .await?;

        let search_results: Vec<SearchResult> = results
            .result
            .into_iter()
            .map(|point| {
                let payload = point.payload;

                SearchResult {
                    id: point.id.map(|id| format!("{:?}", id)).unwrap_or_default(),
                    url: get_string_payload(&payload, "url"),
                    title: get_string_payload(&payload, "title"),
                    chunk_text: get_string_payload(&payload, "chunk_text"),
                    chunk_index: get_int_payload(&payload, "chunk_index") as usize,
                    score: point.score,
                    quality_score: get_double_payload(&payload, "quality_score") as f32,
                    content_simhash: get_int_payload(&payload, "content_simhash") as u64,
                }
            })
            .collect();

        Ok(search_results)
    }

    pub async fn delete_by_url(&self, url: &str) -> Result<()> {
        let filter = Filter::must([Condition::matches("url", url.to_string())]);

        self.client
            .delete_points(DeletePointsBuilder::new(COLLECTION_NAME).points(filter))
            .await?;

        Ok(())
    }

    /// Delete all points with URLs containing the given domain.
    pub async fn delete_by_domain(&self, domain: &str) -> Result<()> {
        use qdrant_client::qdrant::{PointId, ScrollPointsBuilder};

        let mut offset: Option<PointId> = None;
        let mut ids_to_delete: Vec<PointId> = Vec::new();

        loop {
            let mut scroll = ScrollPointsBuilder::new(COLLECTION_NAME)
                .limit(100)
                .with_payload(true);

            if let Some(ref off) = offset {
                scroll = scroll.offset(off.clone());
            }

            let result = self.client.scroll(scroll).await?;

            if result.result.is_empty() {
                break;
            }

            for point in &result.result {
                let url = get_string_payload(&point.payload, "url");
                if url.contains(domain) {
                    if let Some(ref id) = point.id {
                        ids_to_delete.push(id.clone());
                    }
                }
            }

            offset = result.next_page_offset;
            if offset.is_none() {
                break;
            }
        }

        if !ids_to_delete.is_empty() {
            self.client
                .delete_points(DeletePointsBuilder::new(COLLECTION_NAME).points(ids_to_delete))
                .await?;
        }

        Ok(())
    }

    /// Delete all points by dropping and recreating the collection.
    pub async fn delete_all_points(&self) -> Result<()> {
        self.client.delete_collection(COLLECTION_NAME).await?;
        self.ensure_collection().await?;
        Ok(())
    }

    pub async fn get_stats(&self) -> Result<CollectionStats> {
        let info = self.client.collection_info(COLLECTION_NAME).await?;

        Ok(CollectionStats {
            points_count: info
                .result
                .map(|r| r.points_count.unwrap_or(0))
                .unwrap_or(0),
        })
    }

    pub async fn check_health(&self) -> Result<bool> {
        match self.client.health_check().await {
            Ok(_) => Ok(true),
            Err(_) => Ok(false),
        }
    }
}

fn get_string_payload(
    payload: &HashMap<String, qdrant_client::qdrant::Value>,
    key: &str,
) -> String {
    payload
        .get(key)
        .and_then(|v| v.kind.as_ref())
        .map(|kind| match kind {
            qdrant_client::qdrant::value::Kind::StringValue(s) => s.clone(),
            _ => String::new(),
        })
        .unwrap_or_default()
}

fn get_double_payload(payload: &HashMap<String, qdrant_client::qdrant::Value>, key: &str) -> f64 {
    payload
        .get(key)
        .and_then(|v| v.kind.as_ref())
        .map(|kind| match kind {
            qdrant_client::qdrant::value::Kind::DoubleValue(d) => *d,
            _ => 0.5,
        })
        .unwrap_or(0.5)
}

fn get_int_payload(payload: &HashMap<String, qdrant_client::qdrant::Value>, key: &str) -> i64 {
    payload
        .get(key)
        .and_then(|v| v.kind.as_ref())
        .map(|kind| match kind {
            qdrant_client::qdrant::value::Kind::IntegerValue(i) => *i,
            _ => 0,
        })
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct CollectionStats {
    pub points_count: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_indexed_chunk() {
        let chunk = IndexedChunk {
            id: "test-id".to_string(),
            url: "https://example.com".to_string(),
            title: "Test Page".to_string(),
            chunk_text: "Some content".to_string(),
            chunk_index: 0,
            page_id: Uuid::new_v4(),
            quality_score: 0.75,
            content_simhash: 0,
        };

        assert_eq!(chunk.url, "https://example.com");
        assert_eq!(chunk.chunk_index, 0);
    }

    #[test]
    fn test_search_result() {
        let result = SearchResult {
            id: "test".to_string(),
            url: "https://example.com".to_string(),
            title: "Test".to_string(),
            chunk_text: "Content".to_string(),
            chunk_index: 0,
            score: 0.95,
            quality_score: 0.8,
            content_simhash: 0,
        };

        assert!(result.score > 0.9);
    }
}
