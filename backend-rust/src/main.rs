use axum::Router;
use mailler_rust::{MaillerState, http_static, with_mailler};
use std::{env, error::Error, net::SocketAddr};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let address: SocketAddr = match env::var("MAILER_RUST_LISTEN") {
        Ok(value) if !value.trim().is_empty() => value.parse()?,
        _ => {
            let port = env::var("PORT")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "3000".into());
            format!("0.0.0.0:{port}").parse()?
        }
    };
    let state = MaillerState::from_environment(address)
        .await?
        .ok_or("Mailer production or isolated contract configuration is required")?;
    let app = with_mailler(Router::new(), state);
    let app = http_static::with_mailer_environment(app)?;
    let app = mailler_rust::telemetry_shipper::with_telemetry_layer(app, "mailler", false);
    let listener = tokio::net::TcpListener::bind(address).await?;
    eprintln!("mailler-rust listening on {address}");
    axum::serve(listener, app).await?;
    Ok(())
}
