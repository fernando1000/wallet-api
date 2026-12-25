use std::time::Duration;

use super::Delay;

pub async fn retry<T, E: std::fmt::Display>(
    attempts: u32,
    wait: Duration,
    mut call: impl AsyncFnMut() -> Result<T, E>,
) -> Result<T, E> {
    let mut attempt = 1;
    loop {
        match call().await {
            Ok(value) => return Ok(value),
            Err(err) if attempt == attempts => return Err(err),
            Err(err) => {
                tracing::warn!(attempt, error = %err, "attempt failed, retrying");
                Delay::new(wait).await;
                attempt += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gives_up_after_the_last_attempt() {
        let mut calls = 0;
        let result: Result<(), String> = retry(3, Duration::from_millis(1), async || {
            calls += 1;
            Err("down".to_string())
        })
        .await;
        assert_eq!(result, Err("down".to_string()));
        assert_eq!(calls, 3);
    }
}
