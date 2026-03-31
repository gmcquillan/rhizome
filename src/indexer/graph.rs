use anyhow::Result;
use rusqlite::{params, Connection};
use uuid::Uuid;

/// A page that links to a given target URL (backlink result).
#[derive(Debug, Clone)]
pub struct LinkEdge {
    pub source_page_id: Uuid,
    pub source_url: String,
    pub source_title: String,
    pub anchor_text: Option<String>,
}

/// A page linked from a given source page (outlink result).
#[derive(Debug, Clone)]
pub struct OutLink {
    pub target_url: String,
    pub anchor_text: Option<String>,
    pub target_title: Option<String>,
}

/// Store outbound links for a source page, replacing any existing edges.
///
/// `links` is a slice of `(target_url, anchor_text)` pairs.
pub fn store_link_edges(
    conn: &Connection,
    source_page_id: Uuid,
    links: &[(String, Option<String>)],
) -> Result<()> {
    delete_link_edges_for_page(conn, source_page_id)?;

    let mut stmt = conn.prepare(
        "INSERT OR IGNORE INTO link_edges (source_page_id, target_url, anchor_text)
         VALUES (?1, ?2, ?3)",
    )?;

    for (target_url, anchor_text) in links {
        stmt.execute(params![
            source_page_id.to_string(),
            target_url,
            anchor_text,
        ])?;
    }

    Ok(())
}

/// Return pages that link to `target_url`, joined with their page metadata.
pub fn get_backlinks(
    conn: &Connection,
    target_url: &str,
    limit: usize,
) -> Result<Vec<LinkEdge>> {
    let mut stmt = conn.prepare(
        r#"
        SELECT le.source_page_id, p.url, p.title, le.anchor_text
        FROM link_edges le
        JOIN pages p ON p.page_id = le.source_page_id
        WHERE le.target_url = ?1
        LIMIT ?2
        "#,
    )?;

    let results = stmt.query_map(params![target_url, limit as i64], |row| {
        let id_str: String = row.get(0)?;
        Ok(LinkEdge {
            source_page_id: id_str.parse().unwrap_or(Uuid::nil()),
            source_url: row.get(1)?,
            source_title: row.get(2)?,
            anchor_text: row.get(3)?,
        })
    })?;

    results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Return pages linked from `source_page_id`, LEFT JOINing pages to get titles
/// for already-indexed targets.
pub fn get_outlinks(
    conn: &Connection,
    source_page_id: Uuid,
    limit: usize,
) -> Result<Vec<OutLink>> {
    let mut stmt = conn.prepare(
        r#"
        SELECT le.target_url, le.anchor_text, p.title
        FROM link_edges le
        LEFT JOIN pages p ON p.url = le.target_url
        WHERE le.source_page_id = ?1
        LIMIT ?2
        "#,
    )?;

    let results = stmt.query_map(params![source_page_id.to_string(), limit as i64], |row| {
        Ok(OutLink {
            target_url: row.get(0)?,
            anchor_text: row.get(1)?,
            target_title: row.get(2)?,
        })
    })?;

    results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Count inbound links to `target_url`.
pub fn get_in_degree(conn: &Connection, target_url: &str) -> Result<usize> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM link_edges WHERE target_url = ?1",
        params![target_url],
        |row| row.get(0),
    )?;
    Ok(count as usize)
}

/// Total number of edges in the link graph.
pub fn get_link_edge_count(conn: &Connection) -> Result<usize> {
    let count: i64 =
        conn.query_row("SELECT COUNT(*) FROM link_edges", [], |row| row.get(0))?;
    Ok(count as usize)
}

/// Delete all outbound edges for a source page.
pub fn delete_link_edges_for_page(conn: &Connection, source_page_id: Uuid) -> Result<()> {
    conn.execute(
        "DELETE FROM link_edges WHERE source_page_id = ?1",
        params![source_page_id.to_string()],
    )?;
    Ok(())
}

/// Compute iterative PageRank and write scores back to `pages.graph_authority`.
///
/// Uses the standard formula with `damping` factor (typically 0.85).
/// Iterates until convergence (`max_delta < 0.001`) or `max_iterations` is
/// reached. Dangling nodes (pages with no outbound edges) distribute their
/// rank evenly across all pages. Scores are normalised to [0, 1] before
/// being written back.
pub fn compute_pagerank(
    conn: &Connection,
    damping: f64,
    max_iterations: usize,
) -> Result<usize> {
    // Gather all pages
    let page_ids: Vec<String> = {
        let mut stmt = conn.prepare("SELECT page_id FROM pages")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let n = page_ids.len();
    if n == 0 {
        return Ok(0);
    }

    // Build a stable index: page_id string -> index
    let idx: std::collections::HashMap<String, usize> = page_ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id.clone(), i))
        .collect();

    // Load all edges
    let edges: Vec<(usize, usize)> = {
        let mut stmt = conn.prepare(
            "SELECT source_page_id, p.page_id
             FROM link_edges le
             JOIN pages p ON p.url = le.target_url",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter_map(|(src, tgt)| {
                let s = idx.get(&src)?;
                let t = idx.get(&tgt)?;
                Some((*s, *t))
            })
            .collect()
    };

    // Out-degree per node
    let mut out_degree = vec![0usize; n];
    for &(src, _) in &edges {
        out_degree[src] += 1;
    }

    // Initialise ranks uniformly
    let mut rank = vec![1.0f64 / n as f64; n];

    for _ in 0..max_iterations {
        // Dangling node mass: sum of rank for pages with no outlinks
        let dangling_sum: f64 = rank
            .iter()
            .enumerate()
            .filter(|&(i, _)| out_degree[i] == 0)
            .map(|(_, &r)| r)
            .sum();

        let mut new_rank = vec![0.0f64; n];

        // Distribute edge contributions
        for &(src, tgt) in &edges {
            new_rank[tgt] += rank[src] / out_degree[src] as f64;
        }

        // Apply damping and dangling node redistribution
        let dangling_contrib = dangling_sum / n as f64;
        let teleport = (1.0 - damping) / n as f64;
        for r in new_rank.iter_mut() {
            *r = damping * (*r + dangling_contrib) + teleport;
        }

        // Check convergence
        let max_delta = rank
            .iter()
            .zip(new_rank.iter())
            .map(|(&a, &b)| (a - b).abs())
            .fold(0.0f64, f64::max);

        rank = new_rank;

        if max_delta < 0.001 {
            break;
        }
    }

    // Normalise to [0, 1]
    let max_rank = rank.iter().cloned().fold(0.0f64, f64::max);
    if max_rank > 0.0 {
        for r in rank.iter_mut() {
            *r /= max_rank;
        }
    }

    // Write back to pages
    let mut update_stmt =
        conn.prepare("UPDATE pages SET graph_authority = ?1 WHERE page_id = ?2")?;
    for (i, page_id) in page_ids.iter().enumerate() {
        update_stmt.execute(params![rank[i], page_id])?;
    }

    Ok(n)
}

/// Read `graph_authority` for a given URL. Returns 0.0 if the URL is not found.
pub fn get_graph_authority(conn: &Connection, url: &str) -> Result<f64> {
    let result = conn.query_row(
        "SELECT graph_authority FROM pages WHERE url = ?1",
        params![url],
        |row| row.get::<_, f64>(0),
    );

    match result {
        Ok(score) => Ok(score),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(0.0),
        Err(e) => Err(e.into()),
    }
}

// ---------------------------------------------------------------------------
// Similarity graph — chunk-level k-NN edges
// ---------------------------------------------------------------------------

/// A similarity edge returned by query functions.
#[derive(Debug, Clone)]
pub struct SimilarityEdge {
    pub neighbor_id: i64,
    pub base_score: f64,
    pub interaction_boost: f64,
    pub combined_score: f64,
}

/// Insert or update a single similarity edge.
///
/// Canonical ordering (chunk_a < chunk_b) is enforced automatically.
/// On conflict the higher `base_score` is kept.
pub fn store_similarity_edge(
    conn: &Connection,
    chunk_a: i64,
    chunk_b: i64,
    base_score: f64,
) -> Result<()> {
    let (a, b) = if chunk_a < chunk_b {
        (chunk_a, chunk_b)
    } else {
        (chunk_b, chunk_a)
    };
    conn.execute(
        "INSERT INTO similarity_edges (chunk_a, chunk_b, base_score)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(chunk_a, chunk_b)
         DO UPDATE SET base_score = MAX(base_score, excluded.base_score)",
        params![a, b, base_score],
    )?;
    Ok(())
}

/// Batch-store multiple similarity edges. Returns the number of rows inserted
/// or updated.
pub fn store_similarity_edges_batch(
    conn: &Connection,
    edges: &[(i64, i64, f64)],
) -> Result<usize> {
    let mut stmt = conn.prepare(
        "INSERT INTO similarity_edges (chunk_a, chunk_b, base_score)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(chunk_a, chunk_b)
         DO UPDATE SET base_score = MAX(base_score, excluded.base_score)",
    )?;

    let mut count = 0usize;
    for &(chunk_a, chunk_b, base_score) in edges {
        if chunk_a == chunk_b {
            continue; // self-loops are meaningless
        }
        let (a, b) = if chunk_a < chunk_b {
            (chunk_a, chunk_b)
        } else {
            (chunk_b, chunk_a)
        };
        stmt.execute(params![a, b, base_score])?;
        count += 1;
    }
    Ok(count)
}

/// Return similarity edges for `chunk_id`, ordered by `combined_score` DESC.
///
/// The query checks both sides of the edge (chunk_a and chunk_b) because the
/// table enforces chunk_a < chunk_b canonical form.
pub fn get_similar_by_id(
    conn: &Connection,
    chunk_id: i64,
    limit: usize,
) -> Result<Vec<SimilarityEdge>> {
    let mut stmt = conn.prepare(
        r#"
        SELECT
            CASE WHEN chunk_a = ?1 THEN chunk_b ELSE chunk_a END AS neighbor_id,
            base_score,
            interaction_boost,
            combined_score
        FROM similarity_edges
        WHERE chunk_a = ?1 OR chunk_b = ?1
        ORDER BY combined_score DESC
        LIMIT ?2
        "#,
    )?;

    let results = stmt.query_map(params![chunk_id, limit as i64], |row| {
        Ok(SimilarityEdge {
            neighbor_id: row.get(0)?,
            base_score: row.get(1)?,
            interaction_boost: row.get(2)?,
            combined_score: row.get(3)?,
        })
    })?;

    results.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Increment the `interaction_boost` on the edge between `id_a` and `id_b`.
///
/// Returns `true` if an edge existed and was updated, `false` otherwise.
pub fn reinforce_pair(
    conn: &Connection,
    id_a: i64,
    id_b: i64,
    boost_delta: f64,
) -> Result<bool> {
    let (a, b) = if id_a < id_b { (id_a, id_b) } else { (id_b, id_a) };
    let rows = conn.execute(
        "UPDATE similarity_edges
         SET interaction_boost = interaction_boost + ?3,
             last_reinforced   = datetime('now')
         WHERE chunk_a = ?1 AND chunk_b = ?2",
        params![a, b, boost_delta],
    )?;
    Ok(rows > 0)
}

/// Multiply all `interaction_boost` values by `decay_factor`.
///
/// Boosts that fall below 0.001 are zeroed out. Returns the number of rows
/// that were actually modified (i.e. had a non-zero boost before decay).
pub fn decay_interaction_boosts(conn: &Connection, decay_factor: f64) -> Result<usize> {
    let rows = conn.execute(
        "UPDATE similarity_edges
         SET interaction_boost =
             CASE WHEN interaction_boost * ?1 < 0.001 THEN 0.0
                  ELSE interaction_boost * ?1
             END
         WHERE interaction_boost > 0.0",
        params![decay_factor],
    )?;
    Ok(rows)
}

/// Total number of edges in the similarity graph.
pub fn get_similarity_edge_count(conn: &Connection) -> Result<usize> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM similarity_edges",
        [],
        |row| row.get(0),
    )?;
    Ok(count as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::fts::{FtsDocument, FtsIndex};
    use rusqlite::Connection;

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
    fn test_store_and_query_link_edges() {
        let fts = setup_test_db();
        let conn = fts.conn();

        let page_a = insert_test_page(&fts, "https://a.example/", "Page A");
        let _page_b = insert_test_page(&fts, "https://b.example/", "Page B");

        let links = vec![
            ("https://b.example/".to_string(), Some("B link".to_string())),
            ("https://c.example/".to_string(), Some("C link".to_string())),
        ];
        store_link_edges(conn, page_a, &links).unwrap();

        // Backlinks to B
        let backlinks = get_backlinks(conn, "https://b.example/", 10).unwrap();
        assert_eq!(backlinks.len(), 1);
        assert_eq!(backlinks[0].source_url, "https://a.example/");
        assert_eq!(backlinks[0].anchor_text.as_deref(), Some("B link"));

        // Outlinks from A
        let outlinks = get_outlinks(conn, page_a, 10).unwrap();
        assert_eq!(outlinks.len(), 2);
        let targets: Vec<&str> = outlinks.iter().map(|o| o.target_url.as_str()).collect();
        assert!(targets.contains(&"https://b.example/"));
        assert!(targets.contains(&"https://c.example/"));

        // In-degree counts
        assert_eq!(get_in_degree(conn, "https://b.example/").unwrap(), 1);
        assert_eq!(get_in_degree(conn, "https://c.example/").unwrap(), 1);
        assert_eq!(get_in_degree(conn, "https://a.example/").unwrap(), 0);
    }

    #[test]
    fn test_store_link_edges_replaces_old() {
        let fts = setup_test_db();
        let conn = fts.conn();

        let page_a = insert_test_page(&fts, "https://a.example/", "Page A");

        // Initial links
        let links_v1 = vec![
            ("https://b.example/".to_string(), None),
            ("https://c.example/".to_string(), None),
        ];
        store_link_edges(conn, page_a, &links_v1).unwrap();
        assert_eq!(get_link_edge_count(conn).unwrap(), 2);

        // Replace with single new link
        let links_v2 = vec![("https://d.example/".to_string(), None)];
        store_link_edges(conn, page_a, &links_v2).unwrap();

        assert_eq!(get_link_edge_count(conn).unwrap(), 1);
        assert_eq!(get_in_degree(conn, "https://b.example/").unwrap(), 0);
        assert_eq!(get_in_degree(conn, "https://c.example/").unwrap(), 0);
        assert_eq!(get_in_degree(conn, "https://d.example/").unwrap(), 1);
    }

    #[test]
    fn test_pagerank_simple_graph() {
        // Graph: A->B, B->C, A->C
        // C has two incoming edges; it should score highest (normalised to ~1.0).
        let fts = setup_test_db();
        let conn = fts.conn();

        let page_a = insert_test_page(&fts, "https://a.example/", "Page A");
        let page_b = insert_test_page(&fts, "https://b.example/", "Page B");
        let _page_c = insert_test_page(&fts, "https://c.example/", "Page C");

        store_link_edges(
            conn,
            page_a,
            &[
                ("https://b.example/".to_string(), None),
                ("https://c.example/".to_string(), None),
            ],
        )
        .unwrap();
        store_link_edges(
            conn,
            page_b,
            &[("https://c.example/".to_string(), None)],
        )
        .unwrap();

        let pages_updated = compute_pagerank(conn, 0.85, 100).unwrap();
        assert_eq!(pages_updated, 3);

        let authority_c = get_graph_authority(conn, "https://c.example/").unwrap();
        let authority_a = get_graph_authority(conn, "https://a.example/").unwrap();
        let authority_b = get_graph_authority(conn, "https://b.example/").unwrap();

        // C is the sink — it receives the most rank and should be normalised to ~1.0
        assert!(
            (authority_c - 1.0).abs() < 0.01,
            "C authority should be ~1.0, got {}",
            authority_c
        );
        // C should strictly dominate A and B
        assert!(
            authority_c > authority_b,
            "C ({}) should beat B ({})",
            authority_c,
            authority_b
        );
        assert!(
            authority_c > authority_a,
            "C ({}) should beat A ({})",
            authority_c,
            authority_a
        );
    }

    #[test]
    fn test_pagerank_empty_graph() {
        let fts = setup_test_db();
        let conn = fts.conn();

        let pages_updated = compute_pagerank(conn, 0.85, 100).unwrap();
        assert_eq!(pages_updated, 0);
    }

    #[test]
    fn test_delete_link_edges() {
        let fts = setup_test_db();
        let conn = fts.conn();

        let page_a = insert_test_page(&fts, "https://a.example/", "Page A");

        let links = vec![
            ("https://b.example/".to_string(), None),
            ("https://c.example/".to_string(), None),
        ];
        store_link_edges(conn, page_a, &links).unwrap();
        assert_eq!(get_link_edge_count(conn).unwrap(), 2);

        delete_link_edges_for_page(conn, page_a).unwrap();
        assert_eq!(get_link_edge_count(conn).unwrap(), 0);
    }

    // -----------------------------------------------------------------------
    // Similarity graph tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_store_and_query_similarity_edges() {
        let fts = setup_test_db();
        let conn = fts.conn();

        // Store three edges from chunk 1
        store_similarity_edge(conn, 1, 2, 0.9).unwrap();
        store_similarity_edge(conn, 1, 3, 0.7).unwrap();
        store_similarity_edge(conn, 1, 4, 0.5).unwrap();

        assert_eq!(get_similarity_edge_count(conn).unwrap(), 3);

        // Query neighbours of chunk 1
        let edges = get_similar_by_id(conn, 1, 10).unwrap();
        assert_eq!(edges.len(), 3);

        // Should be ordered by combined_score DESC (no boost yet, so by base_score)
        assert_eq!(edges[0].neighbor_id, 2);
        assert!((edges[0].base_score - 0.9).abs() < 1e-9);
        assert_eq!(edges[1].neighbor_id, 3);
        assert_eq!(edges[2].neighbor_id, 4);

        // interaction_boost starts at zero
        assert!((edges[0].interaction_boost).abs() < 1e-9);
        // combined_score == base_score when boost is 0
        assert!((edges[0].combined_score - edges[0].base_score).abs() < 1e-9);
    }

    #[test]
    fn test_similarity_canonical_ordering() {
        let fts = setup_test_db();
        let conn = fts.conn();

        // Store with reversed order — should be normalised to (3, 5)
        store_similarity_edge(conn, 5, 3, 0.9).unwrap();

        let edges = get_similar_by_id(conn, 3, 10).unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].neighbor_id, 5);
        assert!((edges[0].base_score - 0.9).abs() < 1e-9);

        // Also reachable from the other side
        let edges_from_5 = get_similar_by_id(conn, 5, 10).unwrap();
        assert_eq!(edges_from_5.len(), 1);
        assert_eq!(edges_from_5[0].neighbor_id, 3);
    }

    #[test]
    fn test_reinforce_and_decay() {
        let fts = setup_test_db();
        let conn = fts.conn();

        store_similarity_edge(conn, 10, 20, 0.8).unwrap();

        // Reinforce the edge
        let updated = reinforce_pair(conn, 10, 20, 0.1).unwrap();
        assert!(updated, "reinforce should return true for existing edge");

        let edges = get_similar_by_id(conn, 10, 5).unwrap();
        assert_eq!(edges.len(), 1);
        assert!((edges[0].interaction_boost - 0.1).abs() < 1e-9);
        assert!((edges[0].combined_score - 0.9).abs() < 1e-9);

        // Decay with factor 0.5 → 0.1 * 0.5 = 0.05
        let decayed = decay_interaction_boosts(conn, 0.5).unwrap();
        assert_eq!(decayed, 1);

        let edges_after = get_similar_by_id(conn, 10, 5).unwrap();
        assert!((edges_after[0].interaction_boost - 0.05).abs() < 1e-9);

        // Decay again with aggressive factor → drops below 0.001 and is zeroed
        decay_interaction_boosts(conn, 0.01).unwrap();
        let edges_zero = get_similar_by_id(conn, 10, 5).unwrap();
        assert!((edges_zero[0].interaction_boost).abs() < 1e-9);
    }

    #[test]
    fn test_reinforce_nonexistent_edge() {
        let fts = setup_test_db();
        let conn = fts.conn();

        // No edge has been stored
        let updated = reinforce_pair(conn, 99, 100, 0.5).unwrap();
        assert!(!updated, "reinforce should return false for missing edge");
    }
}
