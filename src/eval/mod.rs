pub mod metrics;
pub mod triage;

use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::path::Path;

use crate::indexer::{IndexEngine, SearchMode};

/// A single eval query with its ID and text.
#[derive(Debug)]
pub struct EvalQuery {
    pub id: String,
    pub text: String,
}

/// Relevance judgments: query_id -> { url -> relevance_grade }
pub type Qrels = HashMap<String, HashMap<String, u32>>;

/// Scores for a single query.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct QueryScores {
    pub mrr: f64,
    pub ndcg_at_10: f64,
    pub precision_at_10: f64,
    pub success_at_10: f64,
}

/// Aggregate scores across all queries.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AggregateScores {
    pub mean_mrr: f64,
    pub mean_ndcg_at_10: f64,
    pub mean_precision_at_10: f64,
    pub mean_success_at_10: f64,
    pub num_queries: usize,
}

/// Full eval result for serialization as baseline.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EvalResult {
    pub aggregate: AggregateScores,
    pub per_query: HashMap<String, QueryScores>,
}

/// Parse TREC qrels file: `query_id iteration document_url relevance`
pub fn load_qrels(path: &Path) -> Result<Qrels> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read qrels file: {}", path.display()))?;

    let mut qrels: Qrels = HashMap::new();

    for (line_num, line) in content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() != 4 {
            bail!(
                "qrels line {} malformed (expected 4 fields, got {}): {}",
                line_num + 1,
                parts.len(),
                line
            );
        }

        let query_id = parts[0].to_string();
        // parts[1] is iteration, always 0
        let doc_url = parts[2].to_string();
        let relevance: u32 = parts[3]
            .parse()
            .with_context(|| format!("Invalid relevance grade on line {}", line_num + 1))?;

        qrels
            .entry(query_id)
            .or_default()
            .insert(doc_url, relevance);
    }

    Ok(qrels)
}

/// Parse query file: `query_id<tab_or_spaces>query text`
pub fn load_queries(path: &Path) -> Result<Vec<EvalQuery>> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read queries file: {}", path.display()))?;

    let mut queries = Vec::new();

    for (line_num, line) in content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        // Split on first run of whitespace
        let parts: Vec<&str> = line.splitn(2, |c: char| c.is_whitespace()).collect();
        if parts.len() != 2 {
            bail!(
                "queries line {} malformed (expected id and text): {}",
                line_num + 1,
                line
            );
        }

        queries.push(EvalQuery {
            id: parts[0].to_string(),
            text: parts[1].trim().to_string(),
        });
    }

    Ok(queries)
}

/// Run evaluation against the live index.
pub async fn run_eval(
    engine: &IndexEngine,
    queries: &[EvalQuery],
    qrels: &Qrels,
    verbose: bool,
) -> Result<EvalResult> {
    let k = 10;
    let mut per_query = HashMap::new();

    let total_judgments: usize = qrels.values().map(|q| q.len()).sum();
    println!(
        "\n=== Search Quality Evaluation ({} queries, {} judgments) ===\n",
        queries.len(),
        total_judgments
    );

    for query in queries {
        let relevant = match qrels.get(&query.id) {
            Some(r) => r,
            None => {
                println!("  {} — no judgments, skipping", query.id);
                continue;
            }
        };

        let results = engine.search(&query.text, k, SearchMode::Hybrid).await?;
        let ranked_urls: Vec<String> = results.iter().map(|r| r.url.clone()).collect();

        let scores = QueryScores {
            mrr: metrics::mrr(&ranked_urls, relevant),
            ndcg_at_10: metrics::ndcg_at_k(&ranked_urls, relevant, k),
            precision_at_10: metrics::precision_at_k(&ranked_urls, relevant, k),
            success_at_10: metrics::success_at_k(&ranked_urls, relevant, k),
        };

        println!(
            "  {:<20} MRR={:.3}  nDCG@10={:.3}  P@10={:.3}  Success@10={:.0}",
            query.id, scores.mrr, scores.ndcg_at_10, scores.precision_at_10, scores.success_at_10
        );

        if verbose {
            for (i, result) in results.iter().enumerate() {
                let marker = if relevant.get(&result.url).copied().unwrap_or(0) > 0 {
                    "✓"
                } else {
                    " "
                };
                println!(
                    "    {} {:>2}. {:.3}  {}",
                    marker,
                    i + 1,
                    result.score,
                    result.url
                );
            }
            println!();
        }

        per_query.insert(query.id.clone(), scores);
    }

    let n = per_query.len() as f64;
    let aggregate = if n > 0.0 {
        AggregateScores {
            mean_mrr: per_query.values().map(|s| s.mrr).sum::<f64>() / n,
            mean_ndcg_at_10: per_query.values().map(|s| s.ndcg_at_10).sum::<f64>() / n,
            mean_precision_at_10: per_query.values().map(|s| s.precision_at_10).sum::<f64>() / n,
            mean_success_at_10: per_query.values().map(|s| s.success_at_10).sum::<f64>() / n,
            num_queries: per_query.len(),
        }
    } else {
        AggregateScores {
            mean_mrr: 0.0,
            mean_ndcg_at_10: 0.0,
            mean_precision_at_10: 0.0,
            mean_success_at_10: 0.0,
            num_queries: 0,
        }
    };

    println!();
    println!(
        "  {:<20} MRR={:.3}  nDCG@10={:.3}  P@10={:.3}  Success@10={:.3}",
        "Aggregate",
        aggregate.mean_mrr,
        aggregate.mean_ndcg_at_10,
        aggregate.mean_precision_at_10,
        aggregate.mean_success_at_10
    );

    Ok(EvalResult {
        aggregate,
        per_query,
    })
}

/// Save eval result as baseline JSON.
pub fn save_baseline(result: &EvalResult, path: &Path) -> Result<()> {
    let json = serde_json::to_string_pretty(result)?;
    std::fs::write(path, json)?;
    println!("\nBaseline saved to {}", path.display());
    Ok(())
}

/// Load and compare against a saved baseline.
pub fn compare_baseline(current: &EvalResult, path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }

    let content = std::fs::read_to_string(path)?;
    let baseline: EvalResult = serde_json::from_str(&content)?;

    println!("\n  Baseline comparison ({}):", path.display());

    let pairs = [
        (
            "MRR",
            baseline.aggregate.mean_mrr,
            current.aggregate.mean_mrr,
        ),
        (
            "nDCG@10",
            baseline.aggregate.mean_ndcg_at_10,
            current.aggregate.mean_ndcg_at_10,
        ),
        (
            "P@10",
            baseline.aggregate.mean_precision_at_10,
            current.aggregate.mean_precision_at_10,
        ),
        (
            "Success@10",
            baseline.aggregate.mean_success_at_10,
            current.aggregate.mean_success_at_10,
        ),
    ];

    for (name, old, new) in pairs {
        let delta = new - old;
        let arrow = if delta > 0.001 {
            "↑"
        } else if delta < -0.001 {
            "↓"
        } else {
            "="
        };
        println!(
            "    {:<12} {:.3} → {:.3} ({:+.3}) {}",
            name, old, new, delta, arrow
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_load_qrels() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, "q1 0 http://a.com 2").unwrap();
        writeln!(f, "q1 0 http://b.com 1").unwrap();
        writeln!(f, "# comment").unwrap();
        writeln!(f, "q2 0 http://c.com 2").unwrap();

        let qrels = load_qrels(f.path()).unwrap();
        assert_eq!(qrels.len(), 2);
        assert_eq!(qrels["q1"]["http://a.com"], 2);
        assert_eq!(qrels["q1"]["http://b.com"], 1);
        assert_eq!(qrels["q2"]["http://c.com"], 2);
    }

    #[test]
    fn test_load_queries() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, "tech_news     latest tech news").unwrap();
        writeln!(f, "# comment").unwrap();
        writeln!(f, "ai  AI artificial intelligence").unwrap();

        let queries = load_queries(f.path()).unwrap();
        assert_eq!(queries.len(), 2);
        assert_eq!(queries[0].id, "tech_news");
        assert_eq!(queries[0].text, "latest tech news");
        assert_eq!(queries[1].id, "ai");
        assert_eq!(queries[1].text, "AI artificial intelligence");
    }
}
