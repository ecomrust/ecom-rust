//! Runs the local Stripe mock for browser tests.
//!
//! STRIPE_MOCK_ADDR (default 127.0.0.1:12111), STRIPE_MOCK_SECRET_KEY, STRIPE_MOCK_WEBHOOK_SECRET,
//! STRIPE_MOCK_WEBHOOK_URL. POST /mock/webhook with form field `url` changes the webhook target.

use ecom_test_support::stripe_mock::{SECRET_KEY, StripeMock, WEBHOOK_SECRET};

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let addr = var("STRIPE_MOCK_ADDR").unwrap_or_else(|| "127.0.0.1:12111".into());
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    let base = format!("http://{}", listener.local_addr()?);
    let mock = StripeMock::new(&base);
    mock.set_keys(
        &var("STRIPE_MOCK_SECRET_KEY").unwrap_or_else(|| SECRET_KEY.into()),
        &var("STRIPE_MOCK_WEBHOOK_SECRET").unwrap_or_else(|| WEBHOOK_SECRET.into()),
    );
    mock.set_webhook_url(var("STRIPE_MOCK_WEBHOOK_URL").as_deref());
    println!("stripe mock listening on {base}");
    axum::serve(listener, mock.router()).await
}
