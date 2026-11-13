use std::time::Duration;

/// Zbiera czasy i liczy percentyle. Służy do sprawdzania budżetu p95 < 50 ms.
#[derive(Clone, Debug, Default)]
pub struct Latency {
    samples: Vec<Duration>,
}

impl Latency {
    pub fn record(&mut self, sample: Duration) {
        self.samples.push(sample);
    }

    pub fn count(&self) -> usize {
        self.samples.len()
    }

    /// Percentyl metodą najbliższej rangi; `p` od 0 do 100.
    pub fn percentile(&self, p: f64) -> Option<Duration> {
        if self.samples.is_empty() {
            return None;
        }
        let mut sorted = self.samples.clone();
        sorted.sort_unstable();
        let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
        Some(sorted[rank.clamp(1, sorted.len()) - 1])
    }

    pub fn max(&self) -> Option<Duration> {
        self.samples.iter().max().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_use_nearest_rank() {
        let mut latency = Latency::default();
        assert_eq!(latency.percentile(95.0), None);
        for ms in 1..=100 {
            latency.record(Duration::from_millis(ms));
        }
        assert_eq!(latency.percentile(50.0), Some(Duration::from_millis(50)));
        assert_eq!(latency.percentile(95.0), Some(Duration::from_millis(95)));
        assert_eq!(latency.percentile(100.0), latency.max());
        assert_eq!(latency.count(), 100);
    }
}
