#!/usr/bin/env bash
# Populate seed profiles with curated URLs organized by topic.
# Idempotent: safe to re-run (dedup constraints prevent duplicates).

set -euo pipefail

RHIZOME="${RHIZOME:-rhizome}"

echo "=== Populating seed profiles ==="

# --- rust ---
echo "Creating profile: rust"
$RHIZOME seed add rust \
  https://docs.rs \
  https://doc.rust-lang.org/book/ \
  https://doc.rust-lang.org/std/ \
  https://rust-lang.github.io/rfcs/ \
  https://blog.rust-lang.org \
  https://this-week-in-rust.org \
  https://without.boats/blog/ \
  https://smallcultfollowing.com/babysteps/ \
  https://fasterthanli.me \
  https://users.rust-lang.org \
  https://rust-analyzer.github.io

$RHIZOME seed config rust --depth 3 --scope same-domain

# --- go ---
echo "Creating profile: go"
$RHIZOME seed add go \
  https://pkg.go.dev \
  https://go.dev/doc/ \
  https://go.dev/blog/ \
  https://go.dev/ref/spec \
  https://gobyexample.com \
  https://eli.thegreenplace.net \
  https://dave.cheney.net \
  https://research.swtch.com \
  https://golangweekly.com

$RHIZOME seed config go --depth 3 --scope same-domain

# --- databases ---
echo "Creating profile: databases"
$RHIZOME seed add databases \
  https://www.postgresql.org/docs/current/ \
  https://wiki.postgresql.org \
  https://www.pgmustard.com/blog \
  https://www.crunchydata.com/blog \
  https://jepsen.io/analyses \
  https://use-the-index-luke.com \
  https://www.citusdata.com/blog \
  https://brandur.org

$RHIZOME seed config databases --depth 3 --scope same-domain

# --- ecology ---
echo "Creating profile: ecology"
$RHIZOME seed add ecology \
  https://www.permaculturenews.org \
  https://www.resilience.org \
  https://smallfarmfuture.org.uk \
  https://www.lowtechmagazine.com \
  https://permacultureprinciples.com \
  https://www.chelseagreen.com/blog/ \
  https://agroecology.org \
  https://soilhealthinstitute.org

$RHIZOME seed config ecology --depth 2 --scope same-domain

# --- science ---
echo "Creating profile: science"
$RHIZOME seed add science \
  https://arstechnica.com/science/ \
  https://www.quantamagazine.org \
  https://phys.org \
  https://www.nature.com/news \
  https://nautil.us \
  https://www.science.org/news \
  https://ciechanow.ski

$RHIZOME seed config science --depth 2 --scope same-domain

# --- academic ---
echo "Creating profile: academic"
$RHIZOME seed add academic \
  https://arxiv.org/list/cs/recent \
  https://arxiv.org/list/stat/recent \
  https://arxiv.org/list/q-bio/recent \
  https://www.semanticscholar.org \
  https://scholar.google.com

$RHIZOME seed config academic --depth 2 --scope same-domain --rate-limit 4

# --- news ---
echo "Creating profile: news"
$RHIZOME seed add news \
  https://news.ycombinator.com \
  https://tildes.net \
  https://www.reuters.com \
  https://www.theguardian.com/environment \
  https://www.metafilter.com \
  https://tilde.news \
  https://readspike.com \
  https://fark.com \
  https://slashdot.org \
  https://www.techmeme.com \
  https://memeorandum.com

$RHIZOME seed config news --depth 1 --scope same-domain

# --- dev-community ---
echo "Creating profile: dev-community"
$RHIZOME seed add dev-community \
  https://dev.to \
  https://dev.to/t/rust \
  https://dev.to/t/go \
  https://dev.to/t/postgres \
  https://dev.to/t/linux \
  https://dev.to/t/webdev

$RHIZOME seed config dev-community --depth 2 --scope same-domain

# --- fediverse ---
echo "Creating profile: fediverse"
$RHIZOME seed add fediverse \
  https://lemmy.ml \
  https://lemmy.world \
  https://programming.dev \
  https://beehaw.org \
  https://sopuli.xyz

$RHIZOME seed config fediverse --depth 1 --scope same-domain --rate-limit 4

# --- indie-web ---
echo "Creating profile: indie-web"
$RHIZOME seed add indie-web \
  https://ooh.directory \
  https://indieseek.xyz \
  https://wiby.me \
  https://search.marginalia.nu

$RHIZOME seed config indie-web --depth 2 --scope same-domain

echo ""
echo "=== Done ==="
echo "Verify with: rhizome seed list"
