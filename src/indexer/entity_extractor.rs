use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ExtractedEntity {
    pub name: String,
    pub entity_type: String, // "person", "org", "concept", "technology", "place"
    pub confidence: f64,
    pub source: String, // "heuristic" or "llm"
}

#[derive(Debug, Clone)]
pub struct PageEntity {
    pub entity_id: i64,
    pub name: String,
    pub entity_type: String,
    pub mention_count: i64,
    pub source: String,
    pub confidence: f64,
}

#[derive(Debug, Clone)]
pub struct EntityPage {
    pub page_id: String,
    pub url: String,
    pub title: String,
    pub mention_count: i64,
    pub confidence: f64,
}

#[derive(Debug, Clone)]
pub struct EntityInfo {
    pub entity_id: i64,
    pub name: String,
    pub entity_type: String,
    pub page_count: i64,
}

// ---------------------------------------------------------------------------
// Extraction helpers
// ---------------------------------------------------------------------------

/// Month and day names that look capitalized but aren't entities.
static MONTH_NAMES: &[&str] = &[
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

static DAY_NAMES: &[&str] = &[
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// Common transition / stopword-only sequences to reject.
static COMMON_TRANSITIONS: &[&str] = &[
    "The",
    "This",
    "That",
    "These",
    "Those",
    "There",
    "Their",
    "They",
    "However",
    "Therefore",
    "Furthermore",
    "Moreover",
    "Nevertheless",
    "Although",
    "Because",
    "Since",
    "While",
    "When",
    "Where",
    "Which",
    "Who",
    "What",
    "How",
    "Why",
    "Also",
    "But",
    "And",
    "Or",
    "If",
    "In",
    "On",
    "At",
    "To",
    "For",
    "Of",
    "With",
    "By",
    "From",
    "As",
    "Is",
    "Are",
    "Was",
    "Were",
    "Be",
    "Been",
    "Being",
    "Have",
    "Has",
    "Had",
    "Do",
    "Does",
    "Did",
    "It",
    "Its",
];

/// Connector words allowed *between* capitalized words in the same phrase.
static CONNECTORS: &[&str] = &["of", "the", "and", "for", "in", "at", "by", "de", "van"];

/// Determiners that may appear at the sentence start before an entity, but
/// should not be included as part of the entity name itself.
static LEADING_DETERMINERS: &[&str] = &["The", "A", "An"];

fn is_connector(word: &str) -> bool {
    CONNECTORS.contains(&word.to_lowercase().as_str())
}

fn is_capitalized_word(word: &str) -> bool {
    let clean: String = word.chars().filter(|c| c.is_alphabetic()).collect();
    if clean.is_empty() {
        return false;
    }
    let mut chars = clean.chars();
    match chars.next() {
        Some(first) => first.is_uppercase() && chars.any(|c| c.is_lowercase()),
        None => false,
    }
}

/// Returns true if the word is ALL-CAPS and short (likely an abbreviation noise).
fn is_short_all_caps(word: &str) -> bool {
    let clean: String = word.chars().filter(|c| c.is_alphabetic()).collect();
    clean.len() <= 3 && clean == clean.to_uppercase()
}

/// Decide whether a candidate name is a plausible entity.
pub fn is_plausible_entity(name: &str) -> bool {
    let words: Vec<&str> = name.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }

    // Must have at least one actual alphabetic word
    if words.iter().all(|w| w.chars().all(|c| !c.is_alphabetic())) {
        return false;
    }

    // Reject single short all-caps tokens
    if words.len() == 1 && is_short_all_caps(words[0]) {
        return false;
    }

    // Reject single month / day names
    if words.len() == 1 {
        let word = words[0];
        if MONTH_NAMES.contains(&word) || DAY_NAMES.contains(&word) {
            return false;
        }
    }

    // Reject single common transition words
    if words.len() == 1 && COMMON_TRANSITIONS.contains(&words[0]) {
        return false;
    }

    true
}

/// Find sequences of capitalized words (possibly joined by connectors) that are
/// not sentence-initial (i.e., don't immediately follow a period/newline/start).
///
/// Returns a list of `(phrase, is_sentence_initial)` pairs.
pub fn extract_capitalized_sequences(text: &str) -> Vec<String> {
    // Tokenise on whitespace keeping punctuation attached to words.
    let raw_tokens: Vec<&str> = text.split_whitespace().collect();
    if raw_tokens.is_empty() {
        return Vec::new();
    }

    let mut results: Vec<String> = Vec::new();
    let n = raw_tokens.len();
    let mut i = 0;

    // Track whether the previous token ended a sentence.
    let mut prev_ends_sentence = true; // treat very first token as sentence-initial

    while i < n {
        let token = raw_tokens[i];
        // Strip leading/trailing punctuation for checking capitalisation.
        let stripped = token.trim_matches(|c: char| !c.is_alphanumeric());

        if is_capitalized_word(stripped) {
            // Skip leading determiners: "The Foo Bar" -> skip "The", start at "Foo"
            if LEADING_DETERMINERS.contains(&stripped) {
                prev_ends_sentence = ends_sentence(token);
                // If this is "The"/"A"/"An", skip it and let the next word start fresh
                // as non-sentence-initial (the determiner was the sentence-initial token).
                i += 1;
                if i < n {
                    // Treat what follows as non-sentence-initial
                    prev_ends_sentence = false;
                }
                continue;
            }

            // Start of a potential phrase.
            let sentence_initial = prev_ends_sentence;
            let mut phrase_tokens: Vec<&str> = vec![stripped];
            let mut j = i + 1;

            // Extend phrase: consume connectors + following capitalized words.
            while j < n {
                let next_raw = raw_tokens[j];
                let next_stripped = next_raw.trim_matches(|c: char| !c.is_alphanumeric());

                if is_capitalized_word(next_stripped) {
                    phrase_tokens.push(next_stripped);
                    j += 1;
                } else if is_connector(next_stripped) && j + 1 < n {
                    // Peek ahead: the word after the connector must be capitalized.
                    let after_raw = raw_tokens[j + 1];
                    let after_stripped =
                        after_raw.trim_matches(|c: char| !c.is_alphanumeric());
                    if is_capitalized_word(after_stripped) {
                        phrase_tokens.push(next_stripped);
                        phrase_tokens.push(after_stripped);
                        j += 2;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }

            // Only keep multi-word phrases OR non-sentence-initial single words.
            if phrase_tokens.len() > 1 || !sentence_initial {
                let phrase = phrase_tokens.join(" ");
                if is_plausible_entity(&phrase) {
                    results.push(phrase);
                }
            }

            // Advance past the phrase we just consumed.
            // Update sentence boundary: does the last raw token in the phrase end a sentence?
            let last_raw = raw_tokens[j - 1];
            prev_ends_sentence = ends_sentence(last_raw);
            i = j;
        } else {
            prev_ends_sentence = ends_sentence(token);
            i += 1;
        }
    }

    results
}

fn ends_sentence(token: &str) -> bool {
    token.ends_with('.')
        || token.ends_with('!')
        || token.ends_with('?')
        || token.ends_with('\n')
}

// ---------------------------------------------------------------------------
// Public extraction API
// ---------------------------------------------------------------------------

/// Heuristic entity extraction from page title, headings, and body content.
///
/// Title candidates receive confidence 0.8, headings 0.7, content 0.5.
/// Content extraction is multi-word only (single capitalised words in body
/// are too noisy).
pub fn extract_entities_heuristic(
    title: &str,
    headings: &[String],
    content: &str,
) -> Vec<ExtractedEntity> {
    // confidence-weighted candidates: canonical -> highest confidence entity
    let mut seen: HashMap<String, ExtractedEntity> = HashMap::new();

    let mut add = |name: &str, confidence: f64| {
        let canonical = canonicalize(name);
        if canonical.is_empty() {
            return;
        }
        let entity_type = classify_entity_type(name);
        let entry = seen.entry(canonical).or_insert_with(|| ExtractedEntity {
            name: name.to_string(),
            entity_type: entity_type.clone(),
            confidence,
            source: "heuristic".to_string(),
        });
        // Keep highest confidence version
        if confidence > entry.confidence {
            entry.confidence = confidence;
            entry.name = name.to_string();
        }
    };

    // Title — all sequences (single and multi-word)
    for phrase in extract_capitalized_sequences(title) {
        add(&phrase, 0.8);
    }

    // Headings — all sequences
    for heading in headings {
        for phrase in extract_capitalized_sequences(heading) {
            add(&phrase, 0.7);
        }
    }

    // Content — multi-word only (single words too noisy in body text)
    for phrase in extract_capitalized_sequences(content) {
        let words: Vec<&str> = phrase.split_whitespace().collect();
        if words.len() >= 2 {
            add(&phrase, 0.5);
        }
    }

    seen.into_values().collect()
}

// ---------------------------------------------------------------------------
// Classification
// ---------------------------------------------------------------------------

/// Classify an entity name into a broad type.
pub fn classify_entity_type(name: &str) -> String {
    let lower = name.to_lowercase();

    // Organisation markers
    let org_markers = [
        "inc",
        "corp",
        "llc",
        "ltd",
        "foundation",
        "institute",
        "university",
        "college",
        "association",
        "company",
        "group",
    ];
    for marker in &org_markers {
        if lower.contains(marker) {
            return "org".to_string();
        }
    }

    // Technology markers
    let tech_markers = [
        "api",
        "sdk",
        "framework",
        "library",
        "protocol",
        "database",
        "server",
        "engine",
        "platform",
    ];
    for marker in &tech_markers {
        if lower.contains(marker) {
            return "technology".to_string();
        }
    }

    "concept".to_string()
}

// ---------------------------------------------------------------------------
// Canonicalisation
// ---------------------------------------------------------------------------

/// Lowercase and collapse internal whitespace.
pub fn canonicalize(name: &str) -> String {
    name.split_whitespace()
        .map(|w| w.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// Storage functions
// ---------------------------------------------------------------------------

/// Persist extracted entities for a page, replacing any previous associations.
///
/// Returns the number of entity associations inserted.
pub fn store_page_entities(
    conn: &Connection,
    page_id: &str,
    entities: &[ExtractedEntity],
) -> Result<usize> {
    // Delete old associations for this page.
    conn.execute(
        "DELETE FROM page_entities WHERE page_id = ?1",
        params![page_id],
    )?;

    let mut inserted = 0usize;

    for entity in entities {
        let canonical = canonicalize(&entity.name);
        if canonical.is_empty() {
            continue;
        }

        // Upsert entity; on conflict keep the longer display name (likely more specific).
        conn.execute(
            r#"
            INSERT INTO entities (name, entity_type, canonical_name)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(canonical_name, entity_type) DO UPDATE SET
                name = CASE
                    WHEN LENGTH(excluded.name) > LENGTH(entities.name) THEN excluded.name
                    ELSE entities.name
                END
            "#,
            params![entity.name, entity.entity_type, canonical],
        )?;

        // Retrieve the entity_id.
        let entity_id: i64 = conn.query_row(
            "SELECT entity_id FROM entities WHERE canonical_name = ?1 AND entity_type = ?2",
            params![canonical, entity.entity_type],
            |row| row.get(0),
        )?;

        // Insert page-entity association.
        conn.execute(
            r#"
            INSERT INTO page_entities (page_id, entity_id, mention_count, source, confidence)
            VALUES (?1, ?2, 1, ?3, ?4)
            ON CONFLICT(page_id, entity_id) DO UPDATE SET
                mention_count = mention_count + 1,
                confidence = MAX(confidence, excluded.confidence)
            "#,
            params![page_id, entity_id, entity.source, entity.confidence],
        )?;

        inserted += 1;
    }

    Ok(inserted)
}

/// Return entities for a given page.
pub fn get_page_entities(conn: &Connection, page_id: &str) -> Result<Vec<PageEntity>> {
    let mut stmt = conn.prepare(
        r#"
        SELECT e.entity_id, e.name, e.entity_type, pe.mention_count, pe.source, pe.confidence
        FROM page_entities pe
        JOIN entities e ON e.entity_id = pe.entity_id
        WHERE pe.page_id = ?1
        ORDER BY pe.mention_count DESC, e.name ASC
        "#,
    )?;

    let rows = stmt.query_map(params![page_id], |row| {
        Ok(PageEntity {
            entity_id: row.get(0)?,
            name: row.get(1)?,
            entity_type: row.get(2)?,
            mention_count: row.get(3)?,
            source: row.get(4)?,
            confidence: row.get(5)?,
        })
    })?;

    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Return pages that mention a given entity.
pub fn get_pages_for_entity(
    conn: &Connection,
    entity_id: i64,
    limit: usize,
) -> Result<Vec<EntityPage>> {
    let mut stmt = conn.prepare(
        r#"
        SELECT pe.page_id, p.url, p.title, pe.mention_count, pe.confidence
        FROM page_entities pe
        JOIN pages p ON p.page_id = pe.page_id
        WHERE pe.entity_id = ?1
        ORDER BY pe.mention_count DESC
        LIMIT ?2
        "#,
    )?;

    let rows = stmt.query_map(params![entity_id, limit as i64], |row| {
        Ok(EntityPage {
            page_id: row.get(0)?,
            url: row.get(1)?,
            title: row.get(2)?,
            mention_count: row.get(3)?,
            confidence: row.get(4)?,
        })
    })?;

    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Search entities by name using a LIKE match on canonical_name.
pub fn search_entities(
    conn: &Connection,
    query: &str,
    limit: usize,
) -> Result<Vec<EntityInfo>> {
    let pattern = format!("%{}%", query.to_lowercase());

    let mut stmt = conn.prepare(
        r#"
        SELECT e.entity_id, e.name, e.entity_type, COUNT(pe.page_id) AS page_count
        FROM entities e
        LEFT JOIN page_entities pe ON pe.entity_id = e.entity_id
        WHERE e.canonical_name LIKE ?1
        GROUP BY e.entity_id
        ORDER BY page_count DESC, e.name ASC
        LIMIT ?2
        "#,
    )?;

    let rows = stmt.query_map(params![pattern, limit as i64], |row| {
        Ok(EntityInfo {
            entity_id: row.get(0)?,
            name: row.get(1)?,
            entity_type: row.get(2)?,
            page_count: row.get(3)?,
        })
    })?;

    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Return entities shared between two pages.
pub fn get_shared_entities(
    conn: &Connection,
    page_id_a: &str,
    page_id_b: &str,
) -> Result<Vec<EntityInfo>> {
    let mut stmt = conn.prepare(
        r#"
        SELECT e.entity_id, e.name, e.entity_type,
               (SELECT COUNT(*) FROM page_entities WHERE entity_id = e.entity_id) AS page_count
        FROM page_entities pe1
        JOIN page_entities pe2 ON pe1.entity_id = pe2.entity_id AND pe2.page_id = ?2
        JOIN entities e ON e.entity_id = pe1.entity_id
        WHERE pe1.page_id = ?1
        GROUP BY e.entity_id
        ORDER BY e.name ASC
        "#,
    )?;

    let rows = stmt.query_map(params![page_id_a, page_id_b], |row| {
        Ok(EntityInfo {
            entity_id: row.get(0)?,
            name: row.get(1)?,
            entity_type: row.get(2)?,
            page_count: row.get(3)?,
        })
    })?;

    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Return total number of entities in the database.
pub fn get_entity_count(conn: &Connection) -> Result<usize> {
    let count: i64 =
        conn.query_row("SELECT COUNT(*) FROM entities", [], |row| row.get(0))?;
    Ok(count as usize)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::fts::{FtsDocument, FtsIndex};
    use rusqlite::Connection;
    use uuid::Uuid;

    fn setup_test_db() -> FtsIndex {
        let conn = Connection::open_in_memory().unwrap();
        FtsIndex::new(conn).unwrap()
    }

    fn insert_test_page(fts: &FtsIndex, url: &str, title: &str) -> Uuid {
        let page_id = Uuid::new_v4();
        let doc = FtsDocument {
            page_id,
            url: url.to_string(),
            title: title.to_string(),
            description: String::new(),
            content: String::new(),
            quality_score: 0.5,
            heading_count: 0,
            content_simhash: 0,
        };
        fts.index_document(&doc, &page_id.to_string()).unwrap();
        page_id
    }

    #[test]
    fn test_extract_entities_from_headings() {
        let title = "Mozilla Firefox Browser";
        let headings = vec!["Open Source Software".to_string()];
        let content = "";

        let entities = extract_entities_heuristic(title, &headings, content);

        let names: Vec<&str> = entities.iter().map(|e| e.name.as_str()).collect();
        assert!(
            names.iter().any(|&n| n == "Mozilla Firefox Browser" || n == "Mozilla Firefox"),
            "expected 'Mozilla Firefox' in {:?}",
            names
        );
        assert!(
            names.iter().any(|&n| n == "Open Source Software"),
            "expected 'Open Source Software' in {:?}",
            names
        );
    }

    #[test]
    fn test_extract_entities_multi_word_from_content() {
        let title = "";
        let headings: Vec<String> = vec![];
        let content = "The Mozilla Foundation was founded in 2003. \
                        The Linux Foundation supports open-source projects. \
                        Some random text here.";

        let entities = extract_entities_heuristic(title, &headings, content);
        let names: Vec<&str> = entities.iter().map(|e| e.name.as_str()).collect();

        assert!(
            names.iter().any(|&n| n == "Mozilla Foundation"),
            "expected 'Mozilla Foundation' in {:?}",
            names
        );
        assert!(
            names.iter().any(|&n| n == "Linux Foundation"),
            "expected 'Linux Foundation' in {:?}",
            names
        );
    }

    #[test]
    fn test_canonicalize() {
        assert_eq!(canonicalize("Mozilla  Foundation"), "mozilla foundation");
        assert_eq!(canonicalize("  Rust  Programming  Language  "), "rust programming language");
        assert_eq!(canonicalize("REST API"), "rest api");
    }

    #[test]
    fn test_classify_entity_type() {
        assert_eq!(classify_entity_type("Mozilla Foundation"), "org");
        assert_eq!(classify_entity_type("REST API"), "technology");
        assert_eq!(classify_entity_type("Climate Change"), "concept");
        assert_eq!(classify_entity_type("Apache Software Foundation"), "org");
        assert_eq!(classify_entity_type("React Framework"), "technology");
        assert_eq!(classify_entity_type("Harvard University"), "org");
    }

    #[test]
    fn test_store_and_query_entities() {
        let fts = setup_test_db();
        let conn = fts.conn();

        let page_a = insert_test_page(&fts, "https://a.example/rust", "Rust Programming");
        let page_b = insert_test_page(&fts, "https://b.example/rust", "Rust Language");

        let entities_a = vec![
            ExtractedEntity {
                name: "Rust".to_string(),
                entity_type: "concept".to_string(),
                confidence: 0.8,
                source: "heuristic".to_string(),
            },
            ExtractedEntity {
                name: "Mozilla Foundation".to_string(),
                entity_type: "org".to_string(),
                confidence: 0.7,
                source: "heuristic".to_string(),
            },
        ];

        let entities_b = vec![
            ExtractedEntity {
                name: "Rust".to_string(),
                entity_type: "concept".to_string(),
                confidence: 0.8,
                source: "heuristic".to_string(),
            },
            ExtractedEntity {
                name: "Linux Foundation".to_string(),
                entity_type: "org".to_string(),
                confidence: 0.7,
                source: "heuristic".to_string(),
            },
        ];

        let count_a = store_page_entities(conn, &page_a.to_string(), &entities_a).unwrap();
        let count_b = store_page_entities(conn, &page_b.to_string(), &entities_b).unwrap();

        assert_eq!(count_a, 2);
        assert_eq!(count_b, 2);

        // Total unique entities: Rust, Mozilla Foundation, Linux Foundation = 3
        let total = get_entity_count(conn).unwrap();
        assert_eq!(total, 3, "expected 3 unique entities, got {}", total);

        // Page entities for page A
        let page_a_entities = get_page_entities(conn, &page_a.to_string()).unwrap();
        assert_eq!(page_a_entities.len(), 2);
        let a_names: Vec<&str> = page_a_entities.iter().map(|e| e.name.as_str()).collect();
        assert!(a_names.contains(&"Rust"));
        assert!(a_names.contains(&"Mozilla Foundation"));

        // Shared entities between A and B
        let shared = get_shared_entities(conn, &page_a.to_string(), &page_b.to_string()).unwrap();
        assert_eq!(shared.len(), 1, "expected 1 shared entity, got {:?}", shared);
        assert_eq!(shared[0].name, "Rust");

        // Search entities
        let results = search_entities(conn, "rust", 10).unwrap();
        assert!(!results.is_empty(), "search for 'rust' should return results");
        assert!(results.iter().any(|e| e.name == "Rust"));

        // Pages for Rust entity
        let rust_entity = results.iter().find(|e| e.name == "Rust").unwrap();
        let rust_pages = get_pages_for_entity(conn, rust_entity.entity_id, 10).unwrap();
        assert_eq!(rust_pages.len(), 2, "Rust should appear on 2 pages");
    }
}
