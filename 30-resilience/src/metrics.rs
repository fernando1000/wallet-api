use std::sync::atomic::{AtomicU64, Ordering};

use axum::{body::Body, http::Request, middleware::Next, response::Response};

pub struct Metrics {
    requests: [AtomicU64; 5],
    cache_hits: AtomicU64,
    cache_misses: AtomicU64,
}

pub static METRICS: Metrics = Metrics {
    requests: [const { AtomicU64::new(0) }; 5],
    cache_hits: AtomicU64::new(0),
    cache_misses: AtomicU64::new(0),
};

impl Metrics {
    pub fn request(&self, status: u16) {
        let class = (status / 100).clamp(1, 5) as usize - 1;
        self.requests[class].fetch_add(1, Ordering::Relaxed);
    }

    pub fn cache_hit(&self) {
        self.cache_hits.fetch_add(1, Ordering::Relaxed);
    }

    pub fn cache_miss(&self) {
        self.cache_misses.fetch_add(1, Ordering::Relaxed);
    }

    pub fn render(&self) -> String {
        let mut out = String::from(
            "# HELP http_requests_total HTTP requests by status class.\n\
             # TYPE http_requests_total counter\n",
        );
        for (index, count) in self.requests.iter().enumerate() {
            let count = count.load(Ordering::Relaxed);
            out += &format!(
                "http_requests_total{{status=\"{}xx\"}} {count}\n",
                index + 1
            );
        }
        let hits = &self.cache_hits;
        counter(
            &mut out,
            "cache_hits_total",
            "Reads answered by Redis.",
            hits,
        );
        let misses = &self.cache_misses;
        counter(
            &mut out,
            "cache_misses_total",
            "Reads that went to Postgres.",
            misses,
        );
        out
    }
}

fn counter(out: &mut String, name: &str, help: &str, value: &AtomicU64) {
    let value = value.load(Ordering::Relaxed);
    *out += &format!("# HELP {name} {help}\n# TYPE {name} counter\n{name} {value}\n");
}

pub async fn track_requests(request: Request<Body>, next: Next) -> Response {
    let response = next.run(request).await;
    METRICS.request(response.status().as_u16());
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_prometheus_text() {
        let metrics = Metrics {
            requests: [const { AtomicU64::new(0) }; 5],
            cache_hits: AtomicU64::new(0),
            cache_misses: AtomicU64::new(0),
        };
        metrics.request(200);
        metrics.request(201);
        metrics.request(404);
        metrics.cache_hit();
        let text = metrics.render();
        assert!(text.contains("http_requests_total{status=\"2xx\"} 2\n"));
        assert!(text.contains("http_requests_total{status=\"4xx\"} 1\n"));
        assert!(text.contains("cache_hits_total 1\n"));
        assert!(text.contains("cache_misses_total 0\n"));
    }
}
