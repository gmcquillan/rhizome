use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::path::Path;

use crate::indexer::ollama::{ContentClass, OllamaClient};

/// A labeled triage example.
#[derive(Debug)]
pub struct TriageExample {
    pub expected: ContentClass,
    pub title: String,
    pub content_preview: String,
}

/// Results of a triage evaluation run.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TriageEvalResult {
    pub total: usize,
    pub correct: usize,
    pub accuracy: f64,
    pub per_class: HashMap<String, ClassStats>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClassStats {
    pub total: usize,
    pub correct: usize,
    pub accuracy: f64,
}

/// Parse the golden set file.
/// Format: expected_class<tab>title<tab>content_preview
pub fn load_golden_set(path: &Path) -> Result<Vec<TriageExample>> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read triage golden set: {}", path.display()))?;

    let mut examples = Vec::new();

    for (line_num, line) in content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let parts: Vec<&str> = line.splitn(3, '\t').collect();
        if parts.len() != 3 {
            bail!(
                "triage golden set line {} malformed (expected 3 tab-separated fields): {}",
                line_num + 1,
                line
            );
        }

        let expected = match parts[0] {
            "INFORMATIVE" => ContentClass::Informative,
            "DISCUSSION" => ContentClass::Discussion,
            "DATA" => ContentClass::Data,
            "DROSS" => ContentClass::Dross,
            other => bail!(
                "Unknown class '{}' on line {}",
                other,
                line_num + 1
            ),
        };

        examples.push(TriageExample {
            expected,
            title: parts[1].to_string(),
            content_preview: parts[2].to_string(),
        });
    }

    Ok(examples)
}

/// Run classification on all examples and compute accuracy.
pub async fn run_triage_eval(
    ollama: &OllamaClient,
    triage_model: &str,
    examples: &[TriageExample],
    verbose: bool,
) -> Result<TriageEvalResult> {
    let mut total = 0;
    let mut correct = 0;
    let mut per_class: HashMap<String, (usize, usize)> = HashMap::new();

    println!(
        "\n=== Triage Classification Eval ({} examples) ===\n",
        examples.len()
    );

    for example in examples {
        let predicted = ollama
            .classify_content(triage_model, &example.title, &example.content_preview)
            .await?;

        let is_correct = predicted == example.expected;
        total += 1;
        if is_correct {
            correct += 1;
        }

        let class_name = format!("{:?}", example.expected);
        let entry = per_class.entry(class_name.clone()).or_insert((0, 0));
        entry.0 += 1;
        if is_correct {
            entry.1 += 1;
        }

        if verbose {
            let marker = if is_correct { "✓" } else { "✗" };
            let mismatch = if is_correct {
                String::new()
            } else {
                format!(" (got {:?})", predicted)
            };
            println!(
                "  {} {:>12} {}{}",
                marker,
                format!("{:?}", example.expected),
                truncate(&example.title, 60),
                mismatch
            );
        }
    }

    let accuracy = if total > 0 {
        correct as f64 / total as f64
    } else {
        0.0
    };

    let per_class_stats: HashMap<String, ClassStats> = per_class
        .into_iter()
        .map(|(name, (t, c))| {
            (
                name,
                ClassStats {
                    total: t,
                    correct: c,
                    accuracy: if t > 0 { c as f64 / t as f64 } else { 0.0 },
                },
            )
        })
        .collect();

    println!();
    println!("  Overall accuracy: {}/{} ({:.0}%)", correct, total, accuracy * 100.0);
    println!();
    for class in &["Informative", "Discussion", "Data", "Dross"] {
        if let Some(stats) = per_class_stats.get(*class) {
            println!(
                "    {:<12} {}/{} ({:.0}%)",
                class,
                stats.correct,
                stats.total,
                stats.accuracy * 100.0
            );
        }
    }

    Ok(TriageEvalResult {
        total,
        correct,
        accuracy,
        per_class: per_class_stats,
    })
}

/// Save triage eval result as baseline.
pub fn save_baseline(result: &TriageEvalResult, path: &Path) -> Result<()> {
    let json = serde_json::to_string_pretty(result)?;
    std::fs::write(path, json)?;
    println!("\nBaseline saved to {}", path.display());
    Ok(())
}

/// Compare against a saved baseline.
pub fn compare_baseline(current: &TriageEvalResult, path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }

    let content = std::fs::read_to_string(path)?;
    let baseline: TriageEvalResult = serde_json::from_str(&content)?;

    let delta = current.accuracy - baseline.accuracy;
    let arrow = if delta > 0.01 {
        "↑"
    } else if delta < -0.01 {
        "↓"
    } else {
        "="
    };

    println!(
        "\n  Baseline: {:.0}% → {:.0}% ({:+.0}%) {}",
        baseline.accuracy * 100.0,
        current.accuracy * 100.0,
        delta * 100.0,
        arrow
    );

    Ok(())
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_load_golden_set() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, "# comment").unwrap();
        writeln!(f, "INFORMATIVE\tHow Rust Works\tRust is a systems language...").unwrap();
        writeln!(f, "DISCUSSION\tWhat are you playing?\tI've been playing Balatro...").unwrap();
        writeln!(f, "DATA\tHacker News\t1. Show HN...").unwrap();
        writeln!(f, "DROSS\tPrivacy Policy\tWe collect your data...").unwrap();

        let examples = load_golden_set(f.path()).unwrap();
        assert_eq!(examples.len(), 4);
        assert_eq!(examples[0].expected, ContentClass::Informative);
        assert_eq!(examples[1].expected, ContentClass::Discussion);
        assert_eq!(examples[2].expected, ContentClass::Data);
        assert_eq!(examples[3].expected, ContentClass::Dross);
        assert_eq!(examples[0].title, "How Rust Works");
    }

    #[test]
    fn test_load_golden_set_rejects_bad_class() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, "GARBAGE\tTitle\tContent").unwrap();

        let result = load_golden_set(f.path());
        assert!(result.is_err());
    }
}
