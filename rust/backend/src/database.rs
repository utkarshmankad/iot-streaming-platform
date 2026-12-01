use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{env, io, time::Duration};

pub async fn pool(role: &str, password_variable: &str) -> io::Result<PgPool> {
    let url = required("IOT_REGISTRY_JDBC_URL")?;
    let password = required(password_variable)?;
    let Some(postgres_url) = url.strip_prefix("jdbc:postgresql://") else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a PostgreSQL JDBC URL",
        ));
    };
    let options = format!("postgresql://{postgres_url}")
        .parse::<PgConnectOptions>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid registry database URL"))?
        .username(role)
        .password(&password);
    PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await
        .map_err(|_| io::Error::other("cannot connect to the registry database"))
}

pub fn required(name: &str) -> io::Result<String> {
    env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("missing {name}")))
}
