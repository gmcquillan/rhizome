//! End-to-end demo: two Rhizome nodes connected via Hypha.
//! Alice serves a search index. Bob claims an invite and searches Alice's index.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hypha::capability::InviteConfig;
use hypha::node::NodeConfig;
use hypha::HyphaNode;
use tempfile::TempDir;

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[tokio::test]
async fn demo_two_rhizome_nodes_search_via_hypha() {
    // === Alice: create a Hypha node with a search handler ===
    let dir = TempDir::new().unwrap();

    let mut alice = HyphaNode::open(NodeConfig {
        data_dir: dir.path().join("alice"),
        key_created_at: now_unix(),
    })
    .unwrap();

    // Alice's "search engine" — returns mock results about Rust
    alice
        .on_request("search", |req| async move {
            let body: serde_json::Value = serde_json::from_slice(&req.body)
                .map_err(|e| hypha::HyphaError::BadRequest(e.to_string()))?;
            let query = body["query"].as_str().unwrap_or("").to_string();

            let response = serde_json::json!({
                "node": "alice",
                "query": query,
                "count": 2,
                "results": [
                    {
                        "url": "https://doc.rust-lang.org/book/",
                        "title": "The Rust Programming Language",
                        "snippet": "An introductory book about Rust",
                        "score": 0.95,
                        "quality_score": 0.9
                    },
                    {
                        "url": "https://tokio.rs/",
                        "title": "Tokio - An asynchronous Rust runtime",
                        "snippet": "A runtime for writing reliable network applications",
                        "score": 0.88,
                        "quality_score": 0.85
                    }
                ]
            });

            serde_json::to_vec(&response)
                .map_err(|e| hypha::HyphaError::Internal(e.to_string()))
        })
        .await;

    // Alice's seed handler
    alice
        .on_request("seed", |req| async move {
            let url = std::str::from_utf8(&req.body)
                .map_err(|e| hypha::HyphaError::BadRequest(e.to_string()))?;
            println!("  Alice received seed URL: {url}");
            Ok(b"accepted".to_vec())
        })
        .await;

    let alice_addr = alice.listen("127.0.0.1:0".parse().unwrap()).await.unwrap();
    println!("Alice listening on {alice_addr}");
    println!("Alice public key: {}", hex(&alice.public_key()));

    // === Alice creates an invite for Bob ===
    let invite = alice
        .create_invite(InviteConfig {
            scopes: vec!["search".into(), "seed".into()],
            max_claims: 1,
            expires_in: Some(Duration::from_secs(3600)),
            connection_hints: vec![alice_addr.to_string()],
        })
        .unwrap();

    let invite_link = invite.to_link().unwrap();
    println!("\nAlice created invite link ({}... truncated)", &invite_link[..30]);
    println!("Scopes: {:?}", invite.scopes);

    // === Bob: claim the invite and search ===
    let bob = HyphaNode::open(NodeConfig {
        data_dir: dir.path().join("bob"),
        key_created_at: now_unix(),
    })
    .unwrap();

    println!("\nBob public key: {}", hex(&bob.public_key()));
    println!("Bob claiming invite...");

    let alice_peer = bob.claim_invite(&invite_link).await.unwrap();
    println!("Bob connected to Alice!");
    println!("Granted scopes: {:?}", alice_peer.scopes);

    // === Bob searches Alice's index ===
    println!("\n--- Bob searches for 'async rust' ---\n");

    let search_req = serde_json::json!({
        "query": "async rust",
        "limit": 10,
        "mode": "hybrid"
    });
    let response_bytes = alice_peer
        .request("search", &serde_json::to_vec(&search_req).unwrap())
        .await
        .unwrap();

    let response: serde_json::Value = serde_json::from_slice(&response_bytes).unwrap();
    let results = response["results"].as_array().unwrap();

    println!(
        "Got {} results from node '{}':\n",
        response["count"],
        response["node"]
    );
    for (i, r) in results.iter().enumerate() {
        println!(
            "  {}. {} (score: {})",
            i + 1,
            r["title"].as_str().unwrap(),
            r["score"]
        );
        println!("     {}", r["url"].as_str().unwrap());
        println!("     {}", r["snippet"].as_str().unwrap());
        println!();
    }

    assert_eq!(results.len(), 2);
    assert_eq!(response["node"], "alice");

    // === Bob sends a seed URL to Alice ===
    println!("--- Bob sends a seed URL to Alice ---\n");

    let seed_response = alice_peer
        .request("seed", b"https://blog.rust-lang.org/")
        .await
        .unwrap();
    assert_eq!(seed_response, b"accepted");
    println!("  Seed accepted!");

    // === Verify forbidden scope ===
    println!("\n--- Bob tries an unauthorized scope ---\n");
    let result = alice_peer.request("admin", b"hack").await;
    assert!(result.is_err());
    println!("  Correctly rejected: {}", result.unwrap_err());

    println!("\n=== Demo complete! ===");
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
