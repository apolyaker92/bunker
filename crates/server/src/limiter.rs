//! Counts attempts, so that nobody can make too many.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct Limiter {
    pub(crate) hits: HashMap<String, (Duration, VecDeque<Instant>)>,
}

impl Limiter {
    fn trim(queue: &mut VecDeque<Instant>, now: Instant, window: Duration) {
        while queue.front().is_some_and(|at| now.duration_since(*at) > window) {
            queue.pop_front();
        }
    }

    fn count(&mut self, key: &str, window: Duration) -> usize {
        let now = Instant::now();
        self.hits.get_mut(key).map_or(0, |(_, queue)| {
            Self::trim(queue, now, window);
            queue.len()
        })
    }

    fn record(&mut self, key: &str, window: Duration) {
        let now = Instant::now();
        if self.hits.len() > 5000 {
            // Forget old keys so a flood of different names cannot grow this forever.
            // Each key is trimmed with its own window: a short one (typing) must not
            // wipe a long one (failed sign-ins).
            self.hits.retain(|_, (kept, queue)| {
                Self::trim(queue, now, *kept);
                !queue.is_empty()
            });
        }
        let (kept, queue) = self.hits.entry(key.to_owned()).or_default();
        *kept = window;
        Self::trim(queue, now, window);
        queue.push_back(now);
    }

    pub(crate) fn allow(&mut self, key: &str, max: usize, window: Duration) -> bool {
        if self.count(key, window) >= max {
            return false;
        }
        self.record(key, window);
        true
    }
}

#[cfg(test)]
mod limiter_tests {
    use super::Limiter;
    use std::time::Duration;

    #[test]
    fn cleanup_keeps_long_window_counts_when_a_short_window_key_triggers_it() {
        let mut limiter = Limiter::default();
        let long = Duration::from_secs(300);
        for _ in 0..3 {
            limiter.record("login:victim", long);
        }
        for n in 0..5001 {
            limiter.record(&format!("flood:{n}"), long);
        }
        std::thread::sleep(Duration::from_millis(5));
        limiter.record("typing:1", Duration::from_millis(1));
        assert_eq!(limiter.count("login:victim", long), 3);
    }
}
