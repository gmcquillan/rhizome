use chrono::{DateTime, Duration, Utc};
use governor::{Quota, RateLimiter as GovRateLimiter};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::{Arc, RwLock};

type DomainLimiter = GovRateLimiter<
    governor::state::NotKeyed,
    governor::state::InMemoryState,
    governor::clock::DefaultClock,
>;

#[derive(Debug, Clone)]
struct DomainState {
    backoff_until: Option<DateTime<Utc>>,
    consecutive_errors: u32,
    total_requests: u32,
    server_errors: u32,
}

pub struct RateLimiter {
    default_rate: f64,
    domain_limiters: Arc<RwLock<HashMap<String, Arc<DomainLimiter>>>>,
    domain_states: Arc<RwLock<HashMap<String, DomainState>>>,
    domain_delays: Arc<RwLock<HashMap<String, f64>>>,
}

impl RateLimiter {
    pub fn new(default_rate: f64) -> Self {
        Self {
            default_rate,
            domain_limiters: Arc::new(RwLock::new(HashMap::new())),
            domain_states: Arc::new(RwLock::new(HashMap::new())),
            domain_delays: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn set_domain_delay(&self, domain: &str, delay_seconds: f64) {
        let mut delays = self.domain_delays.write().unwrap();
        delays.insert(domain.to_string(), delay_seconds);

        // Also update the limiter
        self.get_or_create_limiter(domain, delay_seconds);
    }

    pub async fn wait_for_domain(&self, domain: &str) {
        // Check if we're in backoff — compute wait duration while holding the lock,
        // then drop the lock before awaiting.
        let wait_duration = {
            let states = self.domain_states.read().unwrap();
            states.get(domain).and_then(|state| {
                state.backoff_until.and_then(|backoff_until| {
                    if backoff_until > Utc::now() {
                        Some(
                            (backoff_until - Utc::now())
                                .to_std()
                                .unwrap_or(std::time::Duration::from_secs(1)),
                        )
                    } else {
                        None
                    }
                })
            })
        };

        if let Some(duration) = wait_duration {
            tokio::time::sleep(duration).await;
        }

        // Wait for rate limiter
        let limiter = self.get_domain_limiter(domain);
        limiter.until_ready().await;
    }

    pub fn record_request(&self, domain: &str) {
        let mut states = self.domain_states.write().unwrap();
        let state = states.entry(domain.to_string()).or_insert(DomainState {
            backoff_until: None,
            consecutive_errors: 0,
            total_requests: 0,
            server_errors: 0,
        });
        state.total_requests += 1;
    }

    pub fn record_success(&self, domain: &str) {
        let mut states = self.domain_states.write().unwrap();
        let state = states.entry(domain.to_string()).or_insert(DomainState {
            backoff_until: None,
            consecutive_errors: 0,
            total_requests: 0,
            server_errors: 0,
        });
        state.backoff_until = None;
        state.consecutive_errors = 0;
    }

    pub fn record_error(&self, domain: &str, is_rate_limit: bool, retry_after: Option<u64>) {
        let mut states = self.domain_states.write().unwrap();
        let current = states.get(domain).cloned().unwrap_or(DomainState {
            backoff_until: None,
            consecutive_errors: 0,
            total_requests: 0,
            server_errors: 0,
        });

        let consecutive_errors = current.consecutive_errors + 1;
        let server_errors = if !is_rate_limit {
            current.server_errors + 1
        } else {
            current.server_errors
        };

        // Calculate backoff duration
        let backoff_seconds = if let Some(retry_after) = retry_after {
            retry_after as i64
        } else if is_rate_limit {
            // Exponential backoff for rate limits: 30, 60, 120, 240 seconds
            30 * (2_i64.pow(consecutive_errors.min(4)))
        } else {
            // Shorter backoff for other errors: 5, 10, 20, 40 seconds
            5 * (2_i64.pow(consecutive_errors.min(4)))
        };

        let backoff_until = Utc::now() + Duration::seconds(backoff_seconds);

        states.insert(
            domain.to_string(),
            DomainState {
                backoff_until: Some(backoff_until),
                consecutive_errors,
                total_requests: current.total_requests,
                server_errors,
            },
        );
    }

    /// Returns true if a domain has a high server error rate (>50% of 5+ requests).
    pub fn is_unhealthy(&self, domain: &str) -> bool {
        let states = self.domain_states.read().unwrap();
        if let Some(state) = states.get(domain) {
            state.total_requests >= 5
                && (state.server_errors as f64 / state.total_requests as f64) > 0.5
        } else {
            false
        }
    }

    /// Returns (server_errors, total_requests) for a domain.
    pub fn domain_error_stats(&self, domain: &str) -> (u32, u32) {
        let states = self.domain_states.read().unwrap();
        states
            .get(domain)
            .map(|s| (s.server_errors, s.total_requests))
            .unwrap_or((0, 0))
    }

    pub fn is_in_backoff(&self, domain: &str) -> bool {
        let states = self.domain_states.read().unwrap();
        if let Some(state) = states.get(domain) {
            if let Some(backoff_until) = state.backoff_until {
                return backoff_until > Utc::now();
            }
        }
        false
    }

    fn get_domain_limiter(&self, domain: &str) -> Arc<DomainLimiter> {
        let rate = {
            let delays = self.domain_delays.read().unwrap();
            delays.get(domain).copied().unwrap_or(self.default_rate)
        };

        self.get_or_create_limiter(domain, rate)
    }

    fn get_or_create_limiter(&self, domain: &str, rate: f64) -> Arc<DomainLimiter> {
        // Check if limiter exists
        {
            let limiters = self.domain_limiters.read().unwrap();
            if let Some(limiter) = limiters.get(domain) {
                return Arc::clone(limiter);
            }
        }

        // Create new limiter
        let mut limiters = self.domain_limiters.write().unwrap();

        // Double-check after acquiring write lock
        if let Some(limiter) = limiters.get(domain) {
            return Arc::clone(limiter);
        }

        // Convert rate (requests per second) to quota
        // Rate of 1.5 req/s = 1 request per 667ms
        let interval_ms = (1000.0 / rate) as u64;
        let quota = Quota::with_period(std::time::Duration::from_millis(interval_ms.max(100)))
            .unwrap()
            .allow_burst(NonZeroU32::new(1).unwrap());

        let limiter = Arc::new(GovRateLimiter::direct(quota));
        limiters.insert(domain.to_string(), Arc::clone(&limiter));

        limiter
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_rate_limiter_basic() {
        let limiter = RateLimiter::new(10.0); // 10 req/s for fast testing

        // First request should be immediate (within reasonable margin for system overhead)
        let start = std::time::Instant::now();
        limiter.wait_for_domain("example.com").await;
        let elapsed = start.elapsed();
        assert!(
            elapsed.as_millis() < 200,
            "First request took too long: {:?}",
            elapsed
        );
    }

    #[test]
    fn test_backoff() {
        let limiter = RateLimiter::new(1.0);

        assert!(!limiter.is_in_backoff("example.com"));

        limiter.record_error("example.com", true, None);
        assert!(limiter.is_in_backoff("example.com"));

        limiter.record_success("example.com");
        assert!(!limiter.is_in_backoff("example.com"));
    }

    #[test]
    fn test_custom_delay() {
        let limiter = RateLimiter::new(1.0);
        limiter.set_domain_delay("slow.com", 0.5); // 1 request per 2 seconds

        let delays = limiter.domain_delays.read().unwrap();
        assert_eq!(delays.get("slow.com"), Some(&0.5));
    }

    #[test]
    fn test_unhealthy_needs_minimum_requests() {
        let limiter = RateLimiter::new(1.0);

        // 3 requests, all errors — not enough samples
        for _ in 0..3 {
            limiter.record_request("flaky.com");
            limiter.record_error("flaky.com", false, None);
        }
        assert!(!limiter.is_unhealthy("flaky.com"));
    }

    #[test]
    fn test_unhealthy_high_error_rate() {
        let limiter = RateLimiter::new(1.0);

        // 6 requests: 4 errors, 2 successes = 67% error rate
        for _ in 0..4 {
            limiter.record_request("sick.com");
            limiter.record_error("sick.com", false, None);
        }
        for _ in 0..2 {
            limiter.record_request("sick.com");
            limiter.record_success("sick.com");
        }
        assert!(limiter.is_unhealthy("sick.com"));

        let (errors, total) = limiter.domain_error_stats("sick.com");
        assert_eq!(errors, 4);
        assert_eq!(total, 6);
    }

    #[test]
    fn test_healthy_with_low_error_rate() {
        let limiter = RateLimiter::new(1.0);

        // 10 requests: 2 errors, 8 successes = 20% error rate
        for _ in 0..2 {
            limiter.record_request("mostly-ok.com");
            limiter.record_error("mostly-ok.com", false, None);
        }
        for _ in 0..8 {
            limiter.record_request("mostly-ok.com");
            limiter.record_success("mostly-ok.com");
        }
        assert!(!limiter.is_unhealthy("mostly-ok.com"));
    }

    #[test]
    fn test_rate_limits_dont_count_as_server_errors() {
        let limiter = RateLimiter::new(1.0);

        // 6 rate-limit errors should not make domain unhealthy
        for _ in 0..6 {
            limiter.record_request("throttled.com");
            limiter.record_error("throttled.com", true, None);
        }
        assert!(!limiter.is_unhealthy("throttled.com"));
    }
}
