use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use loco_rs::cli;
use migration::Migrator;
use rform::app::App;
use rform::services::secret;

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
    runtime.block_on(cli::main::<App, Migrator>())
}
