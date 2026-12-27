use secrecy::{ExposeSecret, SecretString};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AppEnv {
    Development,
    Production,
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum ConfigError {
    #[error("missing environment variable {0}")]
    Missing(&'static str),
    #[error("invalid value for {name}: {value:?}")]
    Invalid { name: &'static str, value: String },
    #[error("{0} must be at least 32 bytes in production")]
    TooShort(&'static str),
    #[error("could not read {name} from {path}")]
    Unreadable { name: &'static str, path: String },
}

#[derive(Debug)]
pub struct Config {
    pub database_url: String,
    pub port: u16,
    pub env: AppEnv,
    pub jwt_secret: SecretString,
    pub webhook_url: String,
    pub redis_url: String,
    pub nats_url: String,
}

impl Config {
    pub fn from_vars<F>(get: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let database_url = get("DATABASE_URL").ok_or(ConfigError::Missing("DATABASE_URL"))?;
        let port = match get("PORT") {
            None => 8080,
            Some(value) => value.parse().map_err(|_| ConfigError::Invalid {
                name: "PORT",
                value,
            })?,
        };
        let env = match get("APP_ENV").as_deref() {
            None | Some("development") => AppEnv::Development,
            Some("production") => AppEnv::Production,
            Some(other) => {
                return Err(ConfigError::Invalid {
                    name: "APP_ENV",
                    value: other.to_string(),
                });
            }
        };
        let jwt_secret = match get("JWT_SECRET_FILE") {
            Some(path) => std::fs::read_to_string(&path)
                .map_err(|_| ConfigError::Unreadable {
                    name: "JWT_SECRET_FILE",
                    path,
                })?
                .trim()
                .to_string(),
            None => get("JWT_SECRET").ok_or(ConfigError::Missing("JWT_SECRET"))?,
        };
        let jwt_secret = SecretString::from(jwt_secret);
        if env == AppEnv::Production && jwt_secret.expose_secret().len() < 32 {
            return Err(ConfigError::TooShort("JWT_SECRET"));
        }
        let webhook_url =
            get("WEBHOOK_URL").unwrap_or_else(|| "http://localhost:9000/webhooks".to_string());
        let redis_url = get("REDIS_URL").unwrap_or_else(|| "redis://localhost:6379".to_string());
        let nats_url = get("NATS_URL").unwrap_or_else(|| "nats://localhost:4222".to_string());
        Ok(Config {
            database_url,
            port,
            env,
            jwt_secret,
            webhook_url,
            redis_url,
            nats_url,
        })
    }

    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_vars(|name| std::env::var(name).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn config_from(vars: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        Config::from_vars(|name| map.get(name).cloned())
    }

    #[test]
    fn typo_in_app_env_is_rejected() {
        let vars = [
            ("DATABASE_URL", "postgres://localhost/test"),
            ("APP_ENV", "prod"),
        ];
        let err = config_from(&vars).unwrap_err();
        assert_eq!(err.to_string(), r#"invalid value for APP_ENV: "prod""#);
    }

    #[test]
    fn missing_database_url_is_an_error() {
        let err = config_from(&[]).unwrap_err();
        assert_eq!(err, ConfigError::Missing("DATABASE_URL"));
    }

    #[test]
    fn defaults_to_port_8080_in_development() {
        let vars = [
            ("DATABASE_URL", "postgres://localhost/test"),
            ("JWT_SECRET", "test secret"),
        ];
        let config = config_from(&vars).unwrap();
        assert_eq!(config.port, 8080);
        assert_eq!(config.env, AppEnv::Development);
    }
}
