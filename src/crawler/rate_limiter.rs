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

    pub fn record_success(&self, domain: &str) {
        let mut states = self.domain_states.write().unwrap();
        states.insert(
            domain.to_string(),
            DomainState {
                backoff_until: None,
                consecutive_errors: 0,
            },
        );
    }

    pub fn record_error(&self, domain: &str, is_rate_limit: bool, retry_after: Option<u64>) {
        let mut states = self.domain_states.write().unwrap();
        let current = states.get(domain).cloned().unwrap_or(DomainState {
            backoff_until: None,
            consecutive_errors: 0,
        });

        let consecutive_errors = current.consecutive_errors + 1;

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
            },
        );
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
}
