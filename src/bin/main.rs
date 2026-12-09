use loco_rs::cli;
use migration::Migrator;
use rform::app::App;
use rform::services::secret;

fn main() -> loco_rs::Result<()> {
    dotenvy::dotenv().ok();
    // Resolve file-backed config secrets before the Tera config template runs.
    secret::export_file_secret_to_env("DATABASE_URL");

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
