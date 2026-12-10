use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use loco_rs::cli;
use migration::Migrator;
use rform::app::App;
use rform::services::{secret, system_settings};
use sea_orm::Database;

/// Lightweight HTTP probe for container HEALTHCHECK so the runtime image does
/// not need `curl` installed.
fn run_healthcheck() -> ! {
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(5150);
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let timeout = Duration::from_secs(5);
    let ok = TcpStream::connect_timeout(&addr, timeout)
        .and_then(|mut stream| {
            stream.set_read_timeout(Some(timeout))?;
            stream.set_write_timeout(Some(timeout))?;
            write!(
                stream,
                "GET /_health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            )?;
            let mut buf = [0u8; 256];
            let n = stream.read(&mut buf)?;
            let head = std::str::from_utf8(&buf[..n]).unwrap_or("");
            Ok(head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200"))
        })
        .unwrap_or(false);
    std::process::exit(if ok { 0 } else { 1 });
}

fn run_disable_login_cap(runtime: &tokio::runtime::Runtime) -> ! {
    let db_url = std::env::var("DATABASE_URL")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "sqlite://rform.sqlite?mode=rwc".to_string());
    let res: Result<(), String> = runtime.block_on(async move {
        let db = Database::connect(&db_url)
            .await
            .map_err(|e| format!("failed to connect to database: {e}"))?;
        system_settings::set_admin_login_cap_enabled(&db, false).await?;
        Ok(())
    });
    match res {
        Ok(()) => {
            println!("Admin login Cap has been disabled in system_settings.");
            println!(
                "Note: if ADMIN_LOGIN_CAP_ENABLED=true is set in environment, remove or set it to false as well."
            );
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("Failed to disable admin login Cap: {e}");
            std::process::exit(1);
        }
    }
}

fn main() -> loco_rs::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        run_healthcheck();
    }

    dotenvy::dotenv().ok();
    // Resolve file-backed config secrets before the Tera config template runs.
    secret::export_file_secret_to_env("DATABASE_URL");
    secret::export_file_secret_to_env("REDIS_URL");

    // The default blocking pool (512 threads) combined with Argon2's 19 MiB
    // per verification is an OOM amplifier: bound it explicitly.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(32)
        .thread_name("rform-worker")
        .build()
        .expect("failed to build tokio runtime");

    if std::env::args().nth(1).as_deref() == Some("disable-login-cap") {
        run_disable_login_cap(&runtime);
    }

    runtime.block_on(cli::main::<App, Migrator>())
}
